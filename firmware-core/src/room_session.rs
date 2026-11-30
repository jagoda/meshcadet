// SPDX-License-Identifier: GPL-3.0-only
//! Room-server client session state machine — pure logic gluing
//! `protocol::room`'s wire codec to a room contact's persisted
//! [`crate::config_store::RoomExtra`] and its conversation history, with no
//! radio or flash I/O of its own. `firmware/src/main.rs` owns the hardware
//! half (TX enqueue, RX dispatch, NVS persistence) and calls into this
//! module for every decision — this is the "MILESTONE-1 WALKING SKELETON"
//! for `meshcadet-room-server-support`: login, learn the granted permission
//! and (on a flood reply) the mesh route, then decode/ACK/dedup/append
//! inbound pushes. Posting, permission-gated compose, keep-alive, and
//! notification-suppression parity are milestone 2 — out of scope here.
//!
//! # The two login-reply forms
//!
//! `simple_room_server`'s `ANON_REQ` login reply can arrive two ways
//! (`protocol::room`'s module doc cites the exact `MyMesh.cpp` lines):
//! - a direct `RESPONSE` datagram — [`decode_login_response_datagram`];
//! - a flood-routed login's bundled `PathExtra::Response`, riding inside a
//!   PATH-return packet — [`decode_login_path_return`]. **This is the case
//!   that actually happens on first contact**: the device has no learned
//!   route to the room server yet, so the `ANON_REQ` itself must be
//!   flood-routed, and the reply comes back the same way. Only the
//!   PATH-return form teaches a mesh route (`RoomLoginOutcome::out_path`);
//!   the direct form implies the sender already had one.
//!
//! # The ACK is non-negotiable
//!
//! The server pushes one post at a time and will not advance `sync_since` or
//! push again until it sees the client's ACK (`MyMesh.cpp:53-110`) — a client
//! that fails to ACK stalls its own sync permanently. [`handle_room_push`]
//! therefore always returns an `ack_hash` the caller MUST transmit, even for
//! a push it recognises as an already-seen duplicate (`entry: None`) —
//! withholding the ACK on a dedup hit would recreate the exact stall this
//! invariant exists to prevent; the dedup is scoped only to "don't
//! double-append history", not "don't re-ACK".
//!
//! # Dedup is content-level, not frame-level
//!
//! `firmware-core::dispatcher::DuplicateFilter` already dedups inbound
//! frames by `protocol::dedup::packet_dedup_key` (payload-type + payload
//! bytes). That catches a byte-identical repeat, but a room-server retry of
//! an unacked push re-encodes with a bumped `attempt` counter
//! (`MyMesh.cpp`'s retry path), which changes the AES-ECB ciphertext and so
//! the frame-level dedup key — even though the logical post is identical.
//! [`handle_room_push`] instead dedups by `(timestamp, text)` against the
//! room conversation's already-known history entries, exactly the content
//! identity `HistoryStore::append_conversation` would otherwise duplicate.

use protocol::codec::{decode_dm_payload, decode_path_return, CodecError, PathExtra};
use protocol::constants::MAX_PATH_SIZE;
use protocol::history::{HistoryEntry, HistoryMsgType, MAX_HISTORY_TEXT_LEN};
use protocol::room::{
    decode_login_response, decode_room_push, encode_keep_alive, encode_room_post,
    room_post_ack_hash, room_push_ack_hash, MAX_POST_TEXT_LEN,
};
pub use protocol::room::{LoginResponse, RoomCodecError, RoomPermission, RoomPush};
use protocol::{Header, PathLen, PayloadType, RouteType};

use crate::config_store::RoomExtra;

// ── Errors ───────────────────────────────────────────────────────────────────

/// Errors from this module's decode helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomSessionError {
    /// Wraps a lower-level DM/PATH-return codec error (MAC mismatch,
    /// truncated payload, …).
    Codec(CodecError),
    /// Wraps a `protocol::room` decode error (truncated login response, a
    /// non-OK login code, …).
    Room(RoomCodecError),
    /// [`decode_login_path_return`] received a well-formed PATH-return with
    /// no bundled `RESPONSE` extra (`PathExtra::Ack` or `PathExtra::None`) —
    /// not a login reply at all.
    NotLoginReply,
}

impl From<CodecError> for RoomSessionError {
    fn from(e: CodecError) -> Self {
        RoomSessionError::Codec(e)
    }
}

impl From<RoomCodecError> for RoomSessionError {
    fn from(e: RoomCodecError) -> Self {
        RoomSessionError::Room(e)
    }
}

// ── Login: encode ────────────────────────────────────────────────────────────

/// Generous capacity for [`encode_room_login_frame`]'s output: `2`-byte outer
/// header/path_len + `1(dest_hash) + 32(sender_pubkey) + 2(HMAC) + 32(AES-ECB
/// ciphertext, comfortably above the `ceil_16(8 + 15 + 1)` = 32-byte worst
/// case)` + the four transport-code bytes a region-scoped frame inserts
/// between the header and `path_len` (`firmware_core::region_scope`). Sized for
/// the scoped (worst) case so one buffer works for both.
pub const MAX_LOGIN_FRAME_LEN: usize =
    2 + crate::region_scope::TRANSPORT_CODE_BYTES + 1 + 32 + 2 + 32;

/// Encode the full outbound frame for a room login: `[header][(transport
/// codes)][path_len = 0 hops][ANON_REQ payload]`. Always flood-routed — a
/// room contact has no learned mesh route on first contact (`out_path`
/// starts empty), and this module does not implement re-login over a learned
/// route (that belongs to milestone 2's keep-alive scheduler).
///
/// `scope` is the boot-time region scope's transport key
/// (`firmware_core::region_scope::RegionScope::emission`): `None` emits the
/// plain `ROUTE_TYPE_FLOOD` frame MeshCadet has always emitted, `Some(key)`
/// emits the region-scoped `TRANSPORT_FLOOD` frame (ADR-0015). The caller owns
/// the fail-closed decision — a region that is configured but cannot be keyed
/// must never reach this function as `None`; it must not be sent at all.
///
/// `sync_since` should be the room's persisted watermark (`RoomExtra::sync_since`)
/// so a resumed session does not re-drain posts the server already delivered.
///
/// Returns the number of bytes written to `out` (`out` must be at least
/// [`MAX_LOGIN_FRAME_LEN`] bytes).
#[allow(clippy::too_many_arguments)]
pub fn encode_room_login_frame(
    shared_secret: &[u8; 32],
    dest_hash: u8,
    sender_pubkey: &[u8; 32],
    timestamp: u32,
    sync_since: u32,
    password: &[u8],
    scope: Option<&[u8; 16]>,
    out: &mut [u8],
) -> usize {
    let path_len = PathLen::new(2, 0).expect("(hash_size 2, 0 hops) is always a valid path_len");
    let payload_len = protocol::room::encode_anon_req_login(
        shared_secret,
        dest_hash,
        sender_pubkey,
        timestamp,
        sync_since,
        password,
        &mut out[2..],
    );
    crate::region_scope::assemble_flood_frame(
        scope,
        out,
        PayloadType::AnonReq,
        path_len,
        payload_len,
    )
}

// ── Login: decode ────────────────────────────────────────────────────────────

/// Outcome of a successful room login, ready to persist into the room's
/// [`RoomExtra`] via [`apply_login_outcome`].
///
/// **Do not assume the permission.** The guest password grants
/// [`RoomPermission::ReadWrite`], but a wrong password on an
/// `allow_read_only` server silently grants [`RoomPermission::Guest`]
/// (read-only) instead — this struct carries whatever the server actually
/// said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomLoginOutcome {
    /// The granted role, as reported by the server's `RESPONSE` — never
    /// assumed from which password was sent.
    pub permissions: RoomPermission,
    /// `Some((path, path_byte_count))` when this reply taught a mesh route
    /// (the flood PATH-return leg). `None` for a direct `RESPONSE` datagram —
    /// no new path to learn.
    pub out_path: Option<([u8; MAX_PATH_SIZE], usize)>,
    /// The room server's own clock at reply time
    /// (`protocol::room::LoginResponse::server_ts` — already decoded out of
    /// every login RESPONSE, `MyMesh.cpp:366-395`). Zero wire change: this
    /// field rides in on a byte the v1.16 server already sends; it was
    /// simply discarded before `meshcadet-room-adopt-server-time`. See
    /// [`adopt_server_clock`]'s doc for how a caller turns this into a
    /// trusted wall clock when GPS has none.
    pub server_ts: u32,
}

/// Decode a direct `RESPONSE` datagram login reply
/// (`Header::payload_type() == PayloadType::Response`).
pub fn decode_login_response_datagram(
    shared_secret: &[u8; 32],
    payload: &[u8],
) -> Result<RoomLoginOutcome, RoomSessionError> {
    let mut pt = [0u8; 32];
    let (_dest_hash, _src_hash, pt_len) = decode_dm_payload(shared_secret, payload, &mut pt)?;
    let resp = decode_login_response(&pt[..pt_len])?;
    Ok(RoomLoginOutcome {
        permissions: resp.permissions,
        out_path: None,
        server_ts: resp.server_ts,
    })
}

/// Decode a flood-routed login reply bundled inside a PATH-return packet
/// (`Header::payload_type() == PayloadType::Path`) — the case that actually
/// happens on first contact. Fails with [`RoomSessionError::NotLoginReply`]
/// if the PATH-return carries no bundled `RESPONSE` extra (an ordinary
/// bundled-ACK PATH-return, or none at all) — use
/// `firmware::handle_path_return`'s existing ACK handling for those.
pub fn decode_login_path_return(
    shared_secret: &[u8; 32],
    payload: &[u8],
) -> Result<RoomLoginOutcome, RoomSessionError> {
    let mut pt = [0u8; 256];
    let (_dest_hash, _src_hash, rp) = decode_path_return(shared_secret, payload, &mut pt)?;
    match rp.extra {
        PathExtra::Response(bundled) => {
            let resp = decode_login_response(&bundled)?;
            Ok(RoomLoginOutcome {
                permissions: resp.permissions,
                out_path: Some((rp.path, rp.path_byte_count)),
                server_ts: resp.server_ts,
            })
        }
        _ => Err(RoomSessionError::NotLoginReply),
    }
}

/// Apply a decoded login outcome to a room's persisted extras: the granted
/// permission is recorded unconditionally (never assumed — see
/// [`RoomLoginOutcome`]'s doc), and `out_path`/`out_path_len` are updated
/// only when this reply actually taught a route (`out_path: Some(..)`) — a
/// direct `RESPONSE` reply teaches no new path, so an already-learned one is
/// left in place rather than blanked back to empty.
///
/// The caller is responsible for persisting the mutated config afterward
/// (same contract [`crate::config_store::ProvisionedConfig::room_extra_mut`]'s
/// own doc states).
pub fn apply_login_outcome(extra: &mut RoomExtra, outcome: &RoomLoginOutcome) {
    extra.permissions = outcome.permissions as u8;
    if let Some((path, path_byte_count)) = outcome.out_path {
        extra.out_path = path;
        // `path_byte_count` is `ReturnPath::path_byte_count`, itself bounded
        // to `path.len() == MAX_PATH_SIZE == 64` by `decode_path_return_plaintext`;
        // `.min` is a defensive belt against `out_path_len` (a `u8`) ever
        // narrowing unsafely if either bound changes independently later.
        extra.out_path_len = path_byte_count.min(u8::MAX as usize) as u8;
    }
}

// ── Session-learned state: standalone persistence ───────────────────────────
//
// `main.rs::run()` hands the whole `ProvisionedConfig` (which owns `RoomExtra`)
// off to the `admin_server` thread before the dispatcher loop that logs into
// rooms and receives pushes ever runs — so that loop has no safe in-place
// handle to `RoomExtra` to mutate. `PersistedRoomSession` is the same three
// learned fields (`permissions`/`sync_since`/`out_path`), persisted instead
// through a small, dedicated NVS store the dispatcher loop owns directly
// (`firmware::room_session::{load,save}_room_session`, mirroring
// `advert_ts_store.rs`'s "own small store" shape) — additive to, not a
// replacement for, the provisioning-time `RoomExtra` seed.

/// Bytes needed for [`decode_persisted_room_session`] to read the CURRENT
/// on-flash format a device may already be carrying:
/// `permissions(1) + sync_since(4) + out_path_len(1) + out_path(MAX_PATH_SIZE)
/// + last_room_ts(4) + trust_byte(1)`.
///
/// The trailing trust byte belonged to the pre-sync-poisoning guard
/// (`last_room_ts_synced`), retired by `meshcadet-room-monotonic-tx-timestamp`
/// — see the "Room TX timestamp" section below for why the guard's premise no
/// longer holds. [`encode_persisted_room_session`] no longer writes it (it
/// wrote no information the new scheme needs), but a device that already ran
/// the guard-era firmware may still have a blob of exactly this length on
/// flash, so [`decode_persisted_room_session`] must still accept — and simply
/// ignore — the trailing byte rather than reject the whole blob. Kept as its
/// own named constant (rather than folded into a size calculation at each
/// call site) purely as the historical record of that longest-ever-written
/// length.
pub const PERSISTED_ROOM_SESSION_LEN: usize = PRE_SYNC_GUARD_LEN + 1;

/// The current, and now also the ongoing, encoded length: `permissions(1) +
/// sync_since(4) + out_path_len(1) + out_path(MAX_PATH_SIZE) +
/// last_room_ts(4)`. Also the exact length of every blob a firmware from
/// before the pre-sync-poisoning guard ever wrote — the guard only ever added
/// a byte on top of this, never changed anything within it, so this same
/// length serves as both "oldest accepted" and "current write" once more.
const PRE_SYNC_GUARD_LEN: usize = 1 + 4 + 1 + MAX_PATH_SIZE + 4;

/// A room-server-sourced wall-clock reading (`server_ts` from a login reply,
/// or `post_ts` from an inbound push) at or above this ceiling cannot be
/// genuine and must never be adopted as this device's trusted wall clock —
/// [`adopt_server_clock`] refuses it (leaves `current` unchanged) rather than
/// adopting it.
///
/// This is deliberately the ONLY plausibility check this module performs on
/// a room timestamp, and deliberately applied here — at the moment an
/// external, untrusted `server_ts`/`post_ts` is about to become trusted
/// state — rather than after the fact on [`PersistedRoomSession::
/// last_room_ts`] (`meshcadet-room-clock-plausibility-bounds`, Finding C).
/// The adopted clock is device-WIDE, not per-room
/// (`firmware/src/main.rs`'s `adopted_server_clock`), so a single
/// misconfigured or hostile room server that hands this device an implausible
/// `server_ts` would otherwise poison the one clock every OTHER,
/// correctly-clocked room's `record_sent_timestamp` ratchets off of
/// (`room_tx_timestamp` -> [`trusted_wall_clock_secs`]) — burning those
/// rooms' replay ceilings for a fault that was never theirs. Bounding the
/// value here, at its one entry point into trusted state, closes that
/// regardless of the adopted clock staying global.
///
/// [`decode_persisted_room_session`] does NOT re-check an already-persisted
/// `last_room_ts` against this ceiling at load time — see that function's
/// doc for why a load-time repair of that field is actively harmful, not
/// corrective (Finding F), and why bounding adoption here is sufficient on
/// its own: no code path can manufacture a fresh implausible `last_room_ts`
/// once its only external contamination source is bounded.
///
/// Chosen as `2100-01-01T00:00:00Z` (`4_102_444_800`): comfortably beyond any
/// device's realistic service life, yet comfortably below `u32::MAX`
/// (`2106`).
pub const ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS: u32 = 4_102_444_800;

/// The session-learned subset of a room's [`RoomExtra`] fields — see the
/// section doc above for why this is persisted through its own store rather
/// than `RoomExtra` in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersistedRoomSession {
    pub permissions: u8,
    pub sync_since: u32,
    pub out_path: [u8; MAX_PATH_SIZE],
    pub out_path_len: u8,
    /// High-water mark of every wall-clock timestamp this room session has
    /// ever sent the server (login, keep-alive, or a prior post — the
    /// server tracks one `last_timestamp` counter per client across all
    /// three, `MyMesh.cpp:435`). Persisted (not just kept in RAM) so a
    /// reboot's fresh, not-yet-GPS-synced clock can never regress below a
    /// value this room has already used — see [`RoomPostError`]'s doc for
    /// why a regression here must be refused, not sent.
    ///
    /// Never seeded from entropy (`meshcadet-room-monotonic-tx-timestamp`):
    /// every value [`room_tx_timestamp`] ever produces is either a genuine
    /// trusted wall-clock reading — itself bounded by
    /// [`ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS`] at the moment it was adopted
    /// ([`adopt_server_clock`]) — or `last_room_ts + 1`, never a random
    /// `u32`. A device that already ran pre-fix firmware, before either
    /// guarantee existed, may still carry an implausibly large value here;
    /// [`decode_persisted_room_session`] deliberately leaves it untouched
    /// rather than resetting it (Finding F,
    /// `meshcadet-room-clock-plausibility-bounds`) — see that function's doc
    /// for why forcing it down is self-harm, not repair.
    pub last_room_ts: u32,
    /// Whether this session has learned a route to the room server AT ALL —
    /// a strictly different question from how many hops that route has.
    ///
    /// **`meshcadet-room-notify-suppression-full-enumeration-fix`'s root
    /// cause.** `out_path_len == 0` used to answer both questions at once,
    /// and they are not the same: a PATH-return whose `path_byte_count` is
    /// `0` (`protocol::codec::decode_path_return_plaintext` — `hop_count`
    /// comes straight off the `path_len` byte and `0` is legal) is a room
    /// server that is this device's DIRECT RADIO NEIGHBOUR. That is a fully
    /// learned, fully usable route-direct target — MeshCore encodes it as
    /// `RouteType::Direct` with a 0-hop `path_len`, exactly what
    /// [`encode_room_direct_prefix`] now emits — yet it lands in
    /// `out_path_len` as `0`, indistinguishable from "nothing learned yet".
    ///
    /// The HIL capture that pinned it (2026-08-01): the room server sat on
    /// the bench next to the device, so every login reply taught a zero-hop
    /// path. `firmware::main`'s scheduler read `out_path_len == 0` as "no
    /// route", took the re-flood branch on every pass — the log's
    /// `login complete ... (learned out_path)` immediately followed by
    /// `has no learned out_path — re-flooding login (attempt 1 ...)`, forever,
    /// at the 30 s initial backoff (the backoff epoch resets on every
    /// successful login, so it never escalated) — and therefore NEVER SENT A
    /// SINGLE KEEP-ALIVE. A keep-alive ACK is [`RoomSyncPhase`]'s normal
    /// closer, and [`RoomKeepAliveStall`] (the input to
    /// [`RoomSyncPhase::note_closer_failed`]) only ticks when keep-alives are
    /// actually sent, so BOTH event-driven closers were structurally
    /// unreachable and every inbound post was silently absorbed.
    ///
    /// **Deliberately RAM-only** — [`encode_persisted_room_session`] does not
    /// write it and the on-flash blob format is unchanged. A reboot re-seeds
    /// it from `out_path_len > 0` ([`decode_persisted_room_session`],
    /// [`Self::from_room_extra`]), so a device that had learned a zero-hop
    /// route comes back up believing it has none, re-floods ONE login, and
    /// relearns it from the reply seconds later — the same flood login every
    /// boot already sends unconditionally. Persisting it instead would mean
    /// growing the blob, and the one spare length
    /// ([`PERSISTED_ROOM_SESSION_LEN`]) is already spent on the retired
    /// guard-era trust byte: a `PRE_SYNC_GUARD_LEN + 1` blob is ambiguous
    /// between the two, and misreading a guard-era `1` as "route known" on a
    /// session with no route would send route-direct keep-alives into the
    /// void. A one-login relearn is much cheaper than that migration hazard.
    pub route_known: bool,
}

impl PersistedRoomSession {
    /// No session learned anything yet — the state a freshly provisioned
    /// room (or one whose dedicated store has never been written) starts
    /// from.
    pub const EMPTY: Self = Self {
        permissions: 0,
        sync_since: 0,
        out_path: [0u8; MAX_PATH_SIZE],
        out_path_len: 0,
        last_room_ts: 0,
        route_known: false,
    };

    /// Snapshot the provisioning-time seed a `RoomExtra` carries (used as the
    /// fallback when this room's dedicated store has nothing persisted yet —
    /// e.g. the very first login attempt after provisioning).
    pub fn from_room_extra(extra: &RoomExtra) -> Self {
        Self {
            permissions: extra.permissions,
            sync_since: extra.sync_since,
            out_path: extra.out_path,
            out_path_len: extra.out_path_len,
            last_room_ts: 0,
            // `RoomExtra` carries the same overloaded sentinel this struct
            // just retired, and no flag of its own — so a provisioning-time
            // seed can only ever claim a route it can prove by hop count.
            // See [`Self::route_known`]'s doc: the cost is one re-flood
            // login, which the boot login sends anyway.
            route_known: extra.out_path_len > 0,
        }
    }

    /// The decoded permission role — mirrors [`RoomExtra::permission`].
    pub fn permission(&self) -> RoomPermission {
        RoomPermission::from_u8(self.permissions)
    }

    /// Whether this session has a learned route to the room server — the
    /// ONE question callers gating route-direct traffic (a keep-alive) or
    /// the re-flood-login branch should ever ask. **Never test
    /// `out_path_len == 0` for this**: a zero-hop route is a learned route
    /// (see [`Self::route_known`]'s doc for the HIL defect that came of
    /// conflating them; `xtask::room_route_known_gate` pins it structurally).
    pub fn has_route(&self) -> bool {
        self.route_known
    }

    /// Forget this session's learned route, so the caller's next scheduler
    /// pass takes the re-flood-login branch and relearns one from scratch.
    /// Clears BOTH halves of the route state — the flag and the hop bytes —
    /// so the two can never disagree.
    pub fn invalidate_route(&mut self) {
        self.route_known = false;
        self.out_path_len = 0;
    }

    /// Apply a login outcome's learned fields — mirrors [`apply_login_outcome`]
    /// for callers persisting through this standalone struct.
    ///
    /// A reply that taught a route marks this session route-known even when
    /// that route is zero hops (`path_byte_count == 0`, a direct-neighbour
    /// server) — see [`Self::route_known`]'s doc. A direct `RESPONSE` reply
    /// teaches no path (`out_path: None`) and so leaves both halves of the
    /// route state exactly as they were.
    pub fn apply_login_outcome(&mut self, outcome: &RoomLoginOutcome) {
        self.permissions = outcome.permissions as u8;
        if let Some((path, path_byte_count)) = outcome.out_path {
            self.out_path = path;
            self.out_path_len = path_byte_count.min(u8::MAX as usize) as u8;
            self.route_known = true;
        }
    }

    /// Record that this room session has just sent the server a frame
    /// timestamped `ts` (login, keep-alive, or a post).
    ///
    /// Advances `last_room_ts` to `ts` if it is a genuine increase — never
    /// regresses: callers that raced or retried with a smaller `ts` leave
    /// the high-water mark untouched — the real anti-replay guarantee
    /// `RoomPostError::NonMonotonicTimestamp` exists to enforce. Plain
    /// ratchet, no other case: `meshcadet-room-monotonic-tx-timestamp`
    /// retired the one-time "first synced send repairs an untrusted
    /// watermark" exception this method used to apply (see the "Room TX
    /// timestamp" section above for why `ts` itself — now always produced
    /// by [`room_tx_timestamp`] — can no longer be poisoned in the first
    /// place, so there is nothing left to repair post-hoc here).
    pub fn record_sent_timestamp(&mut self, ts: u32) {
        if ts > self.last_room_ts {
            self.last_room_ts = ts;
        }
    }

    /// Record an inbound push's `post_ts` against the sync watermark —
    /// advances `sync_since` to `post_ts` if it is a genuine increase, same
    /// "never regress" guard as [`Self::record_sent_timestamp`] applies to
    /// `last_room_ts`. A lower-timestamped push (a retry, or a reorder) must
    /// not rewind `sync_since`: a rewound watermark makes the next
    /// keep-alive's `force_since` tell the server to re-push everything from
    /// the rewound point, a re-drain wider than the content-dedup tail
    /// (`ROOM_RECENT_CAP`) can absorb.
    pub fn record_synced_post_ts(&mut self, post_ts: u32) {
        if post_ts > self.sync_since {
            self.sync_since = post_ts;
        }
    }
}

// ── Room TX timestamp: monotonic, never random ──────────────────────────────
//
// `meshcadet-room-monotonic-tx-timestamp`'s fix. The room-post protocol needs
// per-sender STRICT MONOTONICITY only — the server re-stamps every post with
// its own clock (`MyMesh.cpp:41-51`; see `protocol::room::RoomServerDouble`'s
// `handle_post` doc). Absolute wall-clock accuracy on the wire was never
// required, but `main.rs` used to seed every outbound frame's timestamp
// (login/keep-alive/post alike) from `tx_epoch_base`, itself seeded from
// `esp_random()` at boot. A room login sent BEFORE the first GPS fix — the
// overwhelmingly common case — therefore carried a uniform-random `u32`;
// roughly half of all seeds exceed real Unix time. The server stores
// whatever it's handed as `client->last_timestamp` and silently drops (no
// ACK, no response) every later login/post/keep-alive that isn't strictly
// greater — a no-GPS boot could self-brick a room session, and the poisoned
// server-side watermark outlives any later fix to the client.
//
// [`room_tx_timestamp`] is the replacement rule: `max(trusted_wall_clock_or_0,
// last_room_ts + 1)`. Monotonic (by construction: it is always at least
// `last_room_ts + 1`), never random (it is either a real GPS reading or a
// `+1` bump off the persisted watermark), and never above a genuinely
// GPS-synced wall clock while that clock is untrusted (the untrusted branch
// contributes `0` to the `max`, so the persisted watermark alone decides the
// value — and a device that has never gone far above real time can only
// climb slowly, one bump per send, while unsynced).
//
// This also retires the pre-sync-poisoning guard
// (`last_room_ts_synced`/`effective_last_room_ts`, from
// `meshcadet-room-hil-sender-render-and-clock-post-fixes`): that guard
// existed because an UNSYNCED send under the old `esp_random()` scheme could
// produce a value bigger than any later SYNCED send would ever be, so the
// client had to detect and repair that after the fact. Under this rule an
// unsynced send can never do that — its value is bounded by `last_room_ts +
// 1`, never a fresh random draw — so there is nothing left for a repair-at-
// send-time guard to repair. `decode_persisted_room_session` below still
// repairs an ALREADY-poisoned on-flash value (one a pre-fix firmware wrote),
// but that is a one-time, load-time migration, not a standing mechanism two
// pieces of code would otherwise have to agree on.

/// Compute the next TX timestamp for a room login, keep-alive, or post frame:
/// `max(trusted_wall_clock_secs.unwrap_or(0), last_room_ts + 1)` — see the
/// section doc above for why this is monotonic, never random, and never
/// above a genuinely-synced wall clock while the clock is untrusted.
///
/// `trusted_wall_clock_secs` is `Some(now)` only when the caller's clock
/// source (GPS) is genuinely synced right now — `None` (not a fabricated
/// reading) otherwise. `last_room_ts` is this room session's persisted
/// high-water mark ([`PersistedRoomSession::last_room_ts`]); the caller must
/// advance it via [`PersistedRoomSession::record_sent_timestamp`] once the
/// returned value actually goes out, so the NEXT call sees this send's
/// value as its new floor.
///
/// `saturating_add` rather than `wrapping_add`: a `last_room_ts` at
/// `u32::MAX` — unreachable in practice for any value this module itself
/// ever produces (bounded by [`ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS`] at
/// adoption, or by `+1` bumps off an already-bounded value) and, per
/// [`decode_persisted_room_session`]'s doc, deliberately left un-clamped for
/// a legacy pre-fix blob too — must not wrap back around to a small
/// timestamp, which would itself look like a replay to the server.
pub fn room_tx_timestamp(trusted_wall_clock_secs: Option<u32>, last_room_ts: u32) -> u32 {
    let floor = last_room_ts.saturating_add(1);
    match trusted_wall_clock_secs {
        Some(wall) => wall.max(floor),
        None => floor,
    }
}

// ── Clock provenance: adopting the room server's clock ──────────────────────
//
// `meshcadet-room-adopt-server-time`'s fix. `room_tx_timestamp` above only
// needs a monotonic NONCE — it never required a genuine wall clock. But a
// GPS-denied device has no wall clock at all until its first fix, so every
// rendered room timestamp before that (and every device that never gets a
// fix indoors) is either absent or, pre-`meshcadet-room-clock-ux`, a
// misleading epoch date. `LoginResponse.server_ts`
// (`protocol/src/room.rs:220`) is already decoded out of every login
// RESPONSE and was simply thrown away (no field on `RoomLoginOutcome` to
// carry it) — it is a real wall-clock reading, server-stamped, that arrives
// for free on the very first login. An inbound push's `post_ts` is the same
// kind of reading (server-stamped, `MyMesh.cpp:41-51`), arriving continuously
// rather than once per login.
//
// [`ClockSource`] is the provenance `meshcadet-room-clock-ux` surfaces to the
// user. [`AdoptedServerClock`] is the anchor a caller keeps in RAM —
// deliberately the same "(uptime_ms, unix_secs) anchor, projected forward by
// elapsed uptime" shape `gps::synced_wall_clock_secs` already uses, so a
// caller combining the two sources (`trusted_wall_clock_secs` below) treats
// them uniformly. [`adopt_server_clock`] is the priority + monotonicity rule
// a caller applies every time a `server_ts` (login) or `post_ts` (push)
// arrives; [`trusted_wall_clock_secs`] is the combinator a caller uses every
// tick to decide the one wall-clock reading (and its provenance) actually in
// effect right now.

/// Where the device's current trusted wall-clock reading comes from — the
/// provenance `meshcadet-room-clock-ux` surfaces on the GPS status screen so
/// "why does this say no fix but the time is right?" has a visible answer.
///
/// # `Gps` vs. `GpsUnverified` (`meshcadet-clock-source-provenance-and-
/// sync-age`)
///
/// GPS itself has two provenances (`gps::NmeaDateTime::verified`): a real
/// fix (RMC status `A`, satellite-derived, trustworthy), or the GNSS
/// module's pre-fix battery-backed-RTC-derived sentence (status `V`,
/// accepted behind a plausibility gate but never independently confirmed —
/// the backup RTC can drift, or have been set from a stale prior fix).
/// Before this mission, both collapsed into a single `Gps` variant here, so
/// the GPS status screen's Time-sync row read "GPS time" even on a no-fix
/// device running purely off the RTC-derived guess — dishonest provenance,
/// this mission's Objective. `GpsUnverified` gives that case its own
/// variant, and [`trusted_wall_clock_secs`]'s priority order changes to
/// match: a *verified* GPS sync still always wins, but an *unverified* one
/// no longer automatically outranks an adopted room-server clock — see that
/// function's doc for the decided policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ClockSource {
    /// No trusted wall clock at all — neither a GPS fix nor an adopted room-
    /// server reading has ever landed since boot.
    #[default]
    None,
    /// The device's own GPS has synced the clock from a real, verified fix
    /// (RMC status `A`). Always wins over every other source — see
    /// [`trusted_wall_clock_secs`]'s doc.
    Gps,
    /// The device's own GPS clock is synced, but only from the GNSS
    /// module's pre-fix, battery-backed-RTC-derived sentence (RMC status
    /// `V`) — never independently confirmed. Outranks [`Self::None`] (some
    /// clock beats none) but NOT [`Self::RoomServer`] — see
    /// [`trusted_wall_clock_secs`]'s doc for the room-server-vs-drifted-
    /// GNSS-RTC policy this decides.
    GpsUnverified,
    /// No verified GPS sync, but a room server's own clock (`server_ts` from
    /// a login reply, or `post_ts` from an inbound push) has been adopted
    /// instead. Outranks [`Self::GpsUnverified`] — see
    /// [`trusted_wall_clock_secs`]'s doc.
    RoomServer,
}

/// A wall clock adopted from a room server's own clock, anchored the same
/// way `gps::synced_wall_clock_secs` anchors a GPS sync: the `uptime_ms`
/// reading at the moment the server's timestamp was RECEIVED, paired with
/// the server's timestamp itself. [`Self::now_secs`] projects it forward by
/// elapsed uptime, exactly like the GPS anchor, so a room server heard once
/// at login keeps producing a plausible "now" for as long as the device
/// stays up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdoptedServerClock {
    anchor_uptime_ms: u64,
    anchor_unix_secs: u32,
}

impl AdoptedServerClock {
    /// The current Unix time this anchor projects to, given `now_ms`
    /// (`uptime_ms()`-scale, same clock [`Self::anchor_uptime_ms`] was
    /// captured on). Saturates rather than underflowing if `now_ms` is
    /// somehow before the anchor (defensive — mirrors
    /// `gps::synced_wall_clock_secs`'s own `saturating_sub`).
    pub fn now_secs(&self, now_ms: u64) -> u32 {
        let elapsed_secs = now_ms.saturating_sub(self.anchor_uptime_ms) / 1000;
        self.anchor_unix_secs.saturating_add(elapsed_secs as u32)
    }

    /// Seconds elapsed since this anchor was captured, i.e. since the
    /// room-server timestamp it wraps was adopted — given `now_ms`
    /// (`uptime_ms()`-scale, same clock [`Self::anchor_uptime_ms`] was
    /// captured on). Saturates rather than underflowing — same defensive
    /// posture as [`Self::now_secs`]. `meshcadet-room-clock-ux`'s GPS status
    /// screen surfaces this as the Time-sync row's relative-age line
    /// (`"synced Ns ago"`) whenever [`ClockSource::RoomServer`] is the
    /// active provenance, mirroring what `gps::GpsStatus::clock_sync_age_
    /// secs` already provides while [`ClockSource::Gps`]/[`ClockSource::
    /// GpsUnverified`] is active.
    pub fn age_secs(&self, now_ms: u64) -> u32 {
        (now_ms.saturating_sub(self.anchor_uptime_ms) / 1000) as u32
    }
}

/// Decide whether a freshly-received room-server timestamp (`server_ts` from
/// a login reply, or `post_ts` from an inbound push — both server-stamped,
/// both equally trustworthy as a wall-clock reading, PROVIDED it is
/// plausible at all) should be adopted as this device's
/// [`AdoptedServerClock`], and return the resulting state.
///
/// Three rules:
/// - **Implausible readings are refused outright**
///   (`meshcadet-room-clock-plausibility-bounds`, Finding C). A `server_ts`
///   at or above [`ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS`] cannot be a genuine
///   wall clock and is never adopted — `current` is returned unchanged, as if
///   the reading had never arrived. This is the one point where an
///   untrusted, network-supplied `server_ts`/`post_ts` crosses into trusted
///   device state; checking it here (rather than only after the fact, on the
///   persisted [`PersistedRoomSession::last_room_ts`] value it would
///   otherwise poison via `room_tx_timestamp`) matters because the adopted
///   clock is device-WIDE, not per-room — see that constant's doc for the
///   full mechanism this closes.
/// - **Only a VERIFIED GPS sync outranks server time**
///   (`meshcadet-clock-source-provenance-and-sync-age` — before this
///   mission `gps_verified` was `gps_synced`, true for an unverified,
///   RTC-derived GPS sync too). `gps_verified` true means the device already
///   has a genuine, fix-derived GPS wall clock right now; a room server's
///   reading must never displace THAT, so `current` is returned unchanged
///   (whatever it was — including `None`, which is fine: [`Self`]-adjacent
///   callers only ever consult an [`AdoptedServerClock`] when GPS is *not*
///   verified-synced, via [`trusted_wall_clock_secs`] below, so a stale one
///   left in place here is simply never read while a verified GPS sync
///   remains active). An UNVERIFIED (RTC-derived) GPS sync no longer blocks
///   adoption here — see [`trusted_wall_clock_secs`]'s doc for why a room
///   server's continuously-refreshed, externally-stamped clock is preferred
///   over a GNSS backup RTC reading that is captured once at boot and never
///   independently re-confirmed (it can drift, or have been set from a
///   stale prior fix).
/// - **Never move a trusted clock backwards.** Adopting into `current: None`
///   is always allowed (there is nothing to regress). Once a server clock is
///   already adopted, a new reading is adopted only if it is not a
///   regression relative to what the EXISTING anchor would report right now
///   (`existing.now_secs(now_ms)`) — a stale or reordered reply (e.g. a
///   login-retry racing a newer push) must not drag the clock backwards.
pub fn adopt_server_clock(
    current: Option<AdoptedServerClock>,
    gps_verified: bool,
    now_ms: u64,
    server_ts: u32,
) -> Option<AdoptedServerClock> {
    if gps_verified {
        return current;
    }
    if server_ts >= ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS {
        return current;
    }
    if let Some(existing) = current {
        if server_ts < existing.now_secs(now_ms) {
            return Some(existing);
        }
    }
    Some(AdoptedServerClock {
        anchor_uptime_ms: now_ms,
        anchor_unix_secs: server_ts,
    })
}

// ── sync_since vs. the server's own clock: a RELATIVE plausibility bound ────
//
// `meshcadet-room-inbound-still-dead-after-two-fixes`, Lead B. Two independent
// HIL captures on `b04e53b` (containing both prior room fixes) show a
// provisioned room stuck at `sync_since=1785586431` (persisted, survives
// reflash) while the SAME login reply's `server_ts=1715781356` gets adopted
// as the trusted wall clock — an ≈808-day (≈69.8M-second) gap. `sync_since`
// is compared directly against `post_ts`, a value the room SERVER stamps
// with its own clock (`MyMesh.cpp:41-51`), never against this device's own
// notion of wall time — so a `sync_since` already ahead of what the server
// itself just admitted as "now" can never again be exceeded by any future
// post: the server has nothing left to push, forever, not just slowly. This
// is the "zero posts delivered, indefinitely" shape that was reported,
// independent of the separate keep-alive-cadence defect
// (`RoomSyncPhase::note_relogin`'s doc) that Lead A traced instead.
//
// `ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS` (above) answers a DIFFERENT
// question — "is this server_ts plausible in isolation" (is it before
// 2100) — and 1715781356 (2024-05) passes that check easily. The gap here
// only shows up when `sync_since` is compared AGAINST the server's own
// reading, which is exactly why `decode_persisted_room_session`'s "leave an
// implausible `last_room_ts` alone" stance (Finding F) does NOT transfer to
// `sync_since`: `last_room_ts` is a self-referential anti-replay nonce (no
// harm if client and server already silently agree on an absurd shared
// value), but `sync_since` is a content watermark checked against posts the
// server can only ever stamp with ITS OWN clock — an unrepaired gap here
// does not cost "cosmetic accuracy", it costs "this room can never receive
// another post."

/// How far (in seconds) a room's persisted `sync_since` watermark may sit
/// AHEAD of a freshly-observed room-server clock reading before the gap is
/// treated as an unrecoverable clock regression rather than ordinary
/// propagation/processing skew. Generous relative to any realistic skew
/// (seconds, at most low minutes even for a room server that just
/// rebooted mid-session) and far below the multi-day-to-multi-year gap this
/// bound actually exists to catch — see the section doc above.
pub const SYNC_SINCE_SERVER_CLOCK_SLACK_SECS: u32 = 86_400; // 1 day

/// The smallest legal non-`0` rewind value: `0` is [`encode_keep_alive`]'s
/// own wire sentinel for "leave `sync_since` untouched" (see that
/// function's doc), so a rewind that means "start over from the very
/// beginning" cannot literally be encoded as `0` — `1` is functionally
/// identical for a `u32` Unix-seconds watermark (no room server predates
/// 1970 by more than a second).
pub const SYNC_SINCE_REWIND_FLOOR: u32 = 1;

/// Whether this room's persisted `sync_since` has fallen out of reach of the
/// room server's own clock — see the section doc above for the mechanism
/// and why this must be repaired, unlike `last_room_ts`. `server_ts` is the
/// RAW reading straight off a login reply or push (not gated on whether it
/// was actually adopted as the device's trusted clock — `sync_since` must
/// be reconciled against THIS SPECIFIC SERVER's clock domain regardless of
/// GPS/adoption state elsewhere on the device).
///
/// Returns `Some(`[`SYNC_SINCE_REWIND_FLOOR`]`)` — forcing a full resync —
/// the moment `sync_since` is more than
/// [`SYNC_SINCE_SERVER_CLOCK_SLACK_SECS`] ahead of `server_ts`. `None`
/// (leave `sync_since` exactly as it is) otherwise: `server_ts` unset/absurd
/// (nothing trustworthy to compare against — mirrors [`adopt_server_clock`]'s
/// own implausibility gate), `sync_since` legitimately behind or within
/// slack of `server_ts`, or `sync_since` already at the floor.
pub fn reconcile_sync_since(sync_since: u32, server_ts: u32) -> Option<u32> {
    if server_ts == 0 || server_ts >= ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS {
        return None;
    }
    if sync_since <= server_ts.saturating_add(SYNC_SINCE_SERVER_CLOCK_SLACK_SECS) {
        return None;
    }
    if sync_since == SYNC_SINCE_REWIND_FLOOR {
        return None;
    }
    Some(SYNC_SINCE_REWIND_FLOOR)
}

/// The single wall-clock reading (and its provenance) in effect right now,
/// combining GPS and an adopted room-server clock per a THREE-tier priority
/// rule (`meshcadet-clock-source-provenance-and-sync-age` decided the
/// room-server-vs-drifted-GNSS-RTC policy this mission's Objective calls
/// out — previously GPS unconditionally outranked the room server whether
/// or not it was verified):
///
/// 1. A *verified*, fix-derived GPS sync ([`ClockSource::Gps`]) always wins
///    — a real satellite fix is the one source here with an independent
///    external confirmation.
/// 2. Otherwise, an adopted room-server clock ([`ClockSource::RoomServer`])
///    if one exists — also externally stamped (by the room server), and
///    continuously re-confirmed on every login/push
///    ([`adopt_server_clock`]'s monotonic-advance rule), unlike a GNSS
///    backup RTC reading captured once at boot and never re-checked
///    against anything.
/// 3. Otherwise, an *unverified*, RTC-derived GPS sync
///    ([`ClockSource::GpsUnverified`]) if one exists — still better than no
///    clock at all, just outranked by a room server's fresher, externally-
///    confirmed reading when both are available.
/// 4. [`ClockSource::None`] only when none of the above has ever landed.
///
/// `gps_secs` is the caller's own `gps::synced_wall_clock_secs(now_ms)`
/// reading — `Some` exactly when GPS is synced right now, verified or not.
/// `gps_verified` distinguishes which (`gps::GpsDriver::clock_sync_
/// verified`/`GpsStatus::clock_sync_verified`) — meaningless when `gps_secs`
/// is `None`.
pub fn trusted_wall_clock_secs(
    gps_secs: Option<u32>,
    gps_verified: bool,
    server_clock: Option<AdoptedServerClock>,
    now_ms: u64,
) -> (Option<u32>, ClockSource) {
    match (gps_secs, gps_verified) {
        (Some(secs), true) => (Some(secs), ClockSource::Gps),
        _ => match server_clock {
            Some(clock) => (Some(clock.now_secs(now_ms)), ClockSource::RoomServer),
            None => match gps_secs {
                Some(secs) => (Some(secs), ClockSource::GpsUnverified),
                None => (None, ClockSource::None),
            },
        },
    }
}

/// The timestamp to persist in the LOCAL outbound-echo history entry for a
/// just-sent room post — `meshcadet-room-clock-ux`'s fix for the "real bug"
/// its Objective names.
///
/// NEVER the room's wire nonce ([`room_tx_timestamp`]'s output — a
/// monotonic anti-replay value that may bear no relation to real time, by
/// that function's own contract). Only ever a genuine trusted wall-clock
/// reading (`trusted_wall_clock_secs`'s `Some` case — GPS or an adopted
/// room-server clock), or [`protocol::history::TIMESTAMP_UNKNOWN`] when
/// neither has ever synced, so a renderer shows "unknown" rather than
/// computing a false epoch date from the nonce (see that constant's doc).
///
/// A caller passes this same tick's `trusted_wall_clock_secs(..).0` (the
/// `Option<u32>` half of that combinator's return) as `trusted_wall_clock_
/// secs` here.
pub fn room_post_history_timestamp(trusted_wall_clock_secs: Option<u32>) -> u32 {
    trusted_wall_clock_secs.unwrap_or(protocol::history::TIMESTAMP_UNKNOWN)
}

// ── Session-learned state: erase durability (FINDING G) ─────────────────────
//
// `admin_server`'s `ADD_ROOM`/`DEL_ROOM` arms erase this dedicated store
// (`firmware::room_session::delete_room_session`) on the OTHER thread, but
// `main.rs`'s dispatcher loop built its `RoomRuntime` for this room ONCE at
// boot and keeps re-persisting that room's in-memory `session` on every
// login/reflood/keep-alive send, login reply, inbound push, and
// stall-invalidation
// (`firmware::room_session::save_room_session`'s call sites). Left alone,
// the very next one of those re-persists resurrects the blob the erase just
// removed — the eraser and the resurrector are racing with no cross-thread
// signal between them, and the resurrector always runs again eventually.
//
// The fix is an erase EPOCH, kept in the same dedicated NVS namespace as a
// tiny 1-byte counter alongside each room's session blob (see
// `firmware::room_session`'s `room_epoch_key`): `delete_room_session` bumps
// it every time it runs, and `RoomRuntime` remembers the epoch it saw at
// boot (`load_room_epoch`). `save_room_session` re-reads the CURRENT epoch
// immediately before every write and refuses to write if it no longer
// matches what this room's runtime remembered — an erase that happened
// since boot is visible via that epoch mismatch even though the two threads
// share no other state. [`room_session_persist_is_current`] is the pure
// decision the hardware layer defers to; [`next_room_session_epoch`] is the
// pure bump. Both are trivial, but keeping them here (rather than inlined
// into the `esp_idf_svc`-dependent hardware layer) is what makes the
// mechanism itself provable on host — see this module's tests below for the
// full del/re-add-without-reboot scenario this closes.

/// Whether a room's in-memory session (loaded, or last confirmed persisted,
/// under `remembered_epoch`) is still safe to write back to the dedicated
/// NVS store. `current_epoch` is the epoch as it stands in the store right
/// now, re-read immediately before the write. A mismatch means
/// `delete_room_session` erased this room's store since `remembered_epoch`
/// was captured — the caller's in-memory session is now stale relative to
/// that erase and must not resurrect the blob it just removed.
pub fn room_session_persist_is_current(remembered_epoch: u8, current_epoch: u8) -> bool {
    remembered_epoch == current_epoch
}

/// Advance a room's erase epoch by one, wrapping at the `u8` boundary.
/// Wraparound is a non-issue in practice (it would take 256 del/re-adds of
/// the SAME room, all without an intervening reboot, to coincide with a
/// stale `RoomRuntime`'s remembered epoch again) — the same "bounded,
/// negligible edge case" posture the 1-byte pubkey routing hash already
/// accepts elsewhere in this module.
pub fn next_room_session_epoch(current: u8) -> u8 {
    current.wrapping_add(1)
}

/// Encode a [`PersistedRoomSession`] into `out` (at least
/// [`PERSISTED_ROOM_SESSION_LEN`] bytes, though only [`PRE_SYNC_GUARD_LEN`]
/// of them are ever written now — see that constant's doc). Returns the
/// number of bytes written. The pre-sync-poisoning guard's trailing trust
/// byte is retired (`meshcadet-room-monotonic-tx-timestamp`) and no longer
/// written; [`decode_persisted_room_session`] still tolerates reading it back
/// from a blob a guard-era firmware already wrote.
pub fn encode_persisted_room_session(state: &PersistedRoomSession, out: &mut [u8]) -> usize {
    out[0] = state.permissions;
    out[1..5].copy_from_slice(&state.sync_since.to_le_bytes());
    out[5] = state.out_path_len;
    out[6..6 + MAX_PATH_SIZE].copy_from_slice(&state.out_path);
    let ts_off = 6 + MAX_PATH_SIZE;
    out[ts_off..ts_off + 4].copy_from_slice(&state.last_room_ts.to_le_bytes());
    PRE_SYNC_GUARD_LEN
}

/// Decode a [`PersistedRoomSession`] blob. `None` if shorter than
/// [`PRE_SYNC_GUARD_LEN`] (genuinely truncated/corrupt) or if `out_path_len`
/// exceeds [`MAX_PATH_SIZE`] (a corrupt/foreign blob).
///
/// Accepts any length at or above [`PRE_SYNC_GUARD_LEN`] — in particular both
/// that exact length (every blob a pre-guard, and now once again every
/// current, firmware writes) and the longer, guard-era
/// [`PERSISTED_ROOM_SESSION_LEN`] (trailing trust byte present) — any bytes
/// beyond [`PRE_SYNC_GUARD_LEN`] are simply ignored; there is no field left
/// to populate from them.
///
/// Does NOT repair an implausible `last_room_ts`. An earlier revision of
/// this function reset a value at or above the plausibility ceiling
/// (`ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS`) back to `0` here. That "repair"
/// is retired (`meshcadet-room-clock-plausibility-bounds`, Finding F): it
/// only ever touched THIS device's own watermark — never the room server's
/// mirrored `client->last_timestamp` (`MyMesh.cpp:345`/`:434`/`:527`), which
/// this code has no way to reach. On a device that was actually posting fine
/// at `last_room_ts + 1` (client and server agree, however absurd the shared
/// value looks), the reset dropped the client's watermark BELOW what the
/// server had already recorded — every subsequent login/post/keep-alive is
/// then `<=` the server's stored value and gets silently dropped (no ACK)
/// forever; only a room-server power cycle recovers it. Leaving the value
/// untouched instead keeps whatever relationship already existed with the
/// server intact: at least as safe in every case, and strictly safer on the
/// case that was actually working.
///
/// This is safe to do unconditionally, not just a lesser evil, because the
/// one remaining question — "can a fresh implausible `last_room_ts` still
/// appear going forward?" — is now answered "no" at its source:
/// [`adopt_server_clock`] bounds every server-supplied reading against the
/// same ceiling before it can ever reach `last_room_ts` via
/// `room_tx_timestamp`. A blob carrying an implausible value can therefore
/// only be a pre-existing artifact of firmware that predates that guarantee,
/// and for exactly that blob, "leave it alone" is the only choice that does
/// not risk breaking a session that already works.
pub fn decode_persisted_room_session(blob: &[u8]) -> Option<PersistedRoomSession> {
    if blob.len() < PRE_SYNC_GUARD_LEN {
        return None;
    }
    let permissions = blob[0];
    let sync_since = u32::from_le_bytes(blob[1..5].try_into().ok()?);
    let out_path_len = blob[5];
    if out_path_len as usize > MAX_PATH_SIZE {
        return None;
    }
    let mut out_path = [0u8; MAX_PATH_SIZE];
    out_path.copy_from_slice(&blob[6..6 + MAX_PATH_SIZE]);
    let ts_off = 6 + MAX_PATH_SIZE;
    let last_room_ts = u32::from_le_bytes(blob[ts_off..ts_off + 4].try_into().ok()?);
    Some(PersistedRoomSession {
        permissions,
        sync_since,
        out_path,
        out_path_len,
        last_room_ts,
        // Not on the wire — the blob format is deliberately unchanged. A
        // resumed session can only claim a route it can prove by hop count;
        // a zero-hop one is relearned by the boot login's reply seconds
        // later. See `PersistedRoomSession::route_known`'s doc.
        route_known: out_path_len > 0,
    })
}

// ── Inbound push: decode + ACK + dedup ──────────────────────────────────────

/// Outcome of successfully decoding an inbound room push.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomPushOutcome {
    /// The 4-byte ACK the caller MUST transmit back to the room server —
    /// unconditionally, even when `entry` is `None`. See this module's doc
    /// ("The ACK is non-negotiable").
    pub ack_hash: [u8; 4],
    /// The post's original timestamp — the new `sync_since` watermark to
    /// persist once the caller's ACK transmission actually lands.
    pub post_ts: u32,
    /// `Some(entry)`, ready to append to this room's conversation history,
    /// unless `(timestamp, text)` was already present in the `recent_history`
    /// slice passed to [`handle_room_push`] — a re-delivered push the server
    /// retried because it never heard the first ACK. `None` in that case, so
    /// the caller does not double-append (but still sends `ack_hash` above).
    pub entry: Option<HistoryEntry>,
    /// First 4 bytes of the post author's Ed25519 pubkey
    /// (`protocol::room::RoomPush::author_pubkey_prefix` — see the wire
    /// layout doc at the top of `protocol::room`). A room push carries no
    /// sender NAME on the wire (unlike a channel GRP_TXT's inline `"<name>:
    /// "` text prefix) — only this pubkey prefix. The caller (which owns the
    /// contact list, not this pure module) resolves it to a display name —
    /// `contact.pubkey[0] == author_pubkey_prefix[0]` is the same 1-byte
    /// routing-hash match every other contact lookup in this codebase uses
    /// (`Contact::pub_hash`) — and formats the sender-parity `"<name>: "`
    /// prefix onto the body before it reaches the UI/history store, so
    /// `firmware_core::ui::message_view::build_message_items`'s existing
    /// `is_channel && !m.is_ours` prefix split (already applied to rooms,
    /// which render as `is_channel: true` `ChannelItem`s) picks it up with
    /// no room-specific parsing. Always populated, even when `entry` is
    /// `None` on a dedup hit — cheap to carry and keeps this struct's fields
    /// independently meaningful rather than one gating the other.
    pub author_pubkey_prefix: [u8; 4],
}

/// Decode an inbound room push (`TXT_MSG`, `TXT_TYPE_SIGNED_PLAIN`), compute
/// its ACK hash, and decide — by content, against `recent_history` — whether
/// it duplicates an already-known post.
///
/// `conv_hash` is the room's conversation key (its contact hash — the same
/// value `firmware::history_store` keys the region by and the UI's
/// `messages` map keys by). `recent_history` should be this same
/// conversation's already-known entries (e.g. the flash store's live tail);
/// only `(timestamp, text)` are compared, matching what a room server retry
/// preserves across a bumped `attempt` counter (see this module's doc).
pub fn handle_room_push(
    shared_secret: &[u8; 32],
    payload: &[u8],
    client_pubkey: &[u8; 32],
    conv_hash: u8,
    recent_history: &[HistoryEntry],
) -> Result<RoomPushOutcome, RoomSessionError> {
    let mut pt = [0u8; 256];
    let (_dest_hash, _src_hash, push) = decode_room_push(shared_secret, payload, &mut pt)?;

    let push_body = push.push_body(&pt);
    let ack_hash = room_push_ack_hash(push.post_ts, push.attempt, push_body, client_pubkey);
    let text = &pt[push.text_offset..push.text_offset + push.text_len];

    let entry = if is_duplicate_post(recent_history, push.post_ts, text) {
        None
    } else {
        Some(build_history_entry(conv_hash, push.post_ts, text))
    };

    Ok(RoomPushOutcome {
        ack_hash,
        post_ts: push.post_ts,
        entry,
        author_pubkey_prefix: push.author_pubkey_prefix,
    })
}

/// True if `e` — an error from [`handle_room_push`] — indicates the frame
/// was never a room push at all, rather than a corrupt or malicious one.
///
/// The routing to [`handle_room_push`] in `firmware/src/main.rs::on_receive`
/// is by 1-byte `src_hash` prefix, a 1-in-256 collision away from misrouting
/// a genuine plain DM into this path. [`RoomCodecError::NotSignedPlain`] is
/// exactly [`decode_room_push`]'s documented signal for "this decoded fine
/// but is not `TXT_TYPE_SIGNED_PLAIN`" — i.e. the wire shape of an ordinary
/// plain DM, not a push. Every other error (a MAC mismatch, a truncated
/// payload, …) means the bytes really were garbled or hostile and must NOT
/// fall through. Callers (`handle_room_push_frame`) should route a `true`
/// result to their own plain-DM path instead of dropping the frame.
pub fn is_room_push_misroute(e: &RoomSessionError) -> bool {
    matches!(e, RoomSessionError::Room(RoomCodecError::NotSignedPlain))
}

/// True if a room frame's `dest_hash` (`payload[0]`) addresses `our_pub_hash`.
///
/// A room server delivers each post/login-reply to every member as a
/// *separate*, per-recipient-encrypted DM: `dest_hash` names the intended
/// recipient, and the ciphertext is under a shared secret unique to that
/// `(server, member)` pair. `firmware/src/main.rs::on_receive` routes an
/// inbound TXT_MSG/RESPONSE into the room path by `src_hash` (the room's own
/// hash) alone, so every OTHER member's copy of the same post/reply also
/// reaches this device. Decoding one of those with our own shared secret is
/// not a corruption — it is guaranteed to fail the MAC, because the frame
/// was never encrypted for us. Callers
/// (`handle_room_push_frame`/`handle_room_login_response`) should check this
/// BEFORE attempting a decode, so a not-for-us frame costs neither the
/// wasted decode nor a misleading `MacMismatch` WARN that reads like our own
/// session is broken; log it at diag level and treat the frame as handled
/// instead.
///
/// An empty payload — no `dest_hash` byte at all — reads as `0`, which
/// mismatches every real `pub_hash` other than the vanishingly unlikely
/// `0x00`, so it correctly returns `false` (not for us) rather than panicking.
pub fn is_room_frame_for_us(payload: &[u8], our_pub_hash: u8) -> bool {
    payload.first().copied().unwrap_or(0) == our_pub_hash
}

/// Resolve a room post's sender label for the `"<name>: "` display prefix —
/// the pure half of the sender-render-parity fix (see
/// [`RoomPushOutcome::author_pubkey_prefix`]'s doc for why a room push
/// carries no name on the wire, only this pubkey prefix).
///
/// `contact_name` is whatever the caller's own contact-name lookup found for
/// `author_pubkey_prefix[0]` (== `Contact::pub_hash()`) — `main.rs` owns
/// that lookup (it has the provisioned contact list; this crate does not).
/// `Some(name)` (non-empty) is used verbatim; `None` OR an empty name (a
/// provisioned contact with no display name set) falls back to the
/// lowercase-hex `author_pubkey_prefix`, so every room post gets SOME bold
/// sender prefix — parity with a channel message never means a blank
/// prefix, even for a poster this device doesn't know as a contact.
pub fn room_post_sender_label(
    contact_name: Option<&str>,
    author_pubkey_prefix: &[u8; 4],
) -> String {
    match contact_name {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => format!(
            "{:02x}{:02x}{:02x}{:02x}",
            author_pubkey_prefix[0],
            author_pubkey_prefix[1],
            author_pubkey_prefix[2],
            author_pubkey_prefix[3],
        ),
    }
}

/// A room post is a duplicate of one already in `recent`, by `(timestamp,
/// text)` — see [`handle_room_push`]'s doc for why this is content-level,
/// not the radio's frame-level dedup ring.
///
/// `text` is always the raw wire body (this module never sees a sender-name
/// prefix — see [`RoomPushOutcome::author_pubkey_prefix`]'s doc), but a
/// stored `recent` entry may or may not carry one: the caller formats a
/// `"<name>: "` prefix onto the body before persisting it (sender-render
/// parity with channel messages), and `recent` is reseeded at boot straight
/// from that same persisted store (`firmware/src/main.rs`'s history-hydrate
/// loop copies loaded entries into `RoomRuntime::recent` verbatim). Comparing
/// a prefixed stored entry against a never-prefixed wire body byte-for-byte
/// would silently break dedup on every reboot — a room-server retry of an
/// unacked pre-reboot post would then double-append instead of being
/// recognised as already-known. Stripping a leading `"<name>: "` off the
/// stored side first (a no-op via `parse_channel_text` when the delimiter
/// isn't present, e.g. from before this formatting existed) keeps the
/// comparison correct regardless of which shape `recent` holds.
fn is_duplicate_post(recent: &[HistoryEntry], post_ts: u32, text: &[u8]) -> bool {
    recent.iter().any(|e| {
        if e.timestamp != post_ts {
            return false;
        }
        let stored = &e.text[..(e.text_len as usize).min(e.text.len())];
        let (_, stored_body) = protocol::codec::parse_channel_text(stored);
        stored_body == text
    })
}

fn build_history_entry(conv_hash: u8, post_ts: u32, text: &[u8]) -> HistoryEntry {
    // Boundary-safe storage clamp: a room post can exceed the 64-byte history
    // budget once the caller's `"<name>: "` prefix is added, and a raw byte
    // cut would leave a partial UTF-8 sequence that reloads as U+FFFD (a blank
    // glyph — see `protocol::emoji`).
    let stored = protocol::truncate_utf8(text, MAX_HISTORY_TEXT_LEN);
    let mut buf = [0u8; MAX_HISTORY_TEXT_LEN];
    buf[..stored.len()].copy_from_slice(stored);
    HistoryEntry {
        sender_hash: conv_hash,
        msg_type: HistoryMsgType::Dm,
        timestamp: post_ts,
        text: buf,
        text_len: stored.len() as u8,
    }
}

// ── Outbound post: Phase A "post semantics" ─────────────────────────────────

/// Errors from [`encode_room_post_checked`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomPostError {
    /// `candidate_ts` is not STRICTLY greater than `last_room_ts` — the
    /// high-water mark of every timestamp this room session has already
    /// sent the server (login, keep-alive, OR a prior post; the server
    /// tracks one `last_timestamp` counter per client across all three,
    /// `MyMesh.cpp:435`). Sending anyway risks exactly the trap this
    /// campaign's Objective calls out: the server treats an EQUAL timestamp
    /// as a retry (post silently discarded, still ACKed) and a LESSER one as
    /// an outright replay (no ACK at all). A caller using [`room_tx_timestamp`]
    /// to compute `candidate_ts` should never actually hit this (that
    /// function's result is always strictly greater than the `last_room_ts`
    /// it was given) — this remains a defense-in-depth guard against a
    /// genuine same-tick collision or a caller that didn't use it, not a
    /// clock-sync gate (that gate was retired — see `room_tx_timestamp`'s
    /// doc) — the caller must surface this to the user rather than
    /// transmit.
    NonMonotonicTimestamp,
}

/// Generous upper bound on [`encode_room_post_checked`]'s output: outer
/// `[header(1)][(transport codes(4))][path_len(1)]` + `encode_room_post`'s own
/// DM-envelope worst case (`2(dest/src hash) + 2(HMAC) +
/// ceil_16(6 + MAX_POST_TEXT_LEN + 1)`). Sized for the region-scoped (worst)
/// case so one buffer serves both.
pub const MAX_POST_FRAME_LEN: usize = 2
    + crate::region_scope::TRANSPORT_CODE_BYTES
    + 2
    + (((6 + MAX_POST_TEXT_LEN + 1) / 16) + 1) * 16;

/// Checked, wire-ready encode of a room post (Phase A "post semantics"):
/// `[header=Flood|TransportFlood/TxtMsg][(codes)][path_len=0-hop][DM envelope]`
/// — the same "flood, addressed by dest_hash" shape
/// [`encode_room_login_frame`] already uses, since a room contact worth
/// posting to has necessarily already reached the server once (over flood or a
/// learned direct route) and flood addressing reaches it either way.
///
/// `scope` works exactly as in [`encode_room_login_frame`]: `None` = plain
/// `ROUTE_TYPE_FLOOD` (today's bytes), `Some(key)` = region-scoped
/// `TRANSPORT_FLOOD` (ADR-0015). It changes ONLY the outer framing — the ACK
/// hash and the DM envelope are identical either way, because both derive from
/// the plaintext, not from the header.
///
/// Refuses to encode (returns `Err`, writes nothing) unless `candidate_ts`
/// is STRICTLY greater than `last_room_ts` — see [`RoomPostError`]'s doc.
/// `last_room_ts` must be this room session's full high-water mark (login /
/// keep-alive / prior post), not just a prior call to this function.
///
/// On success returns `(frame_len, expected_ack_hash)`. The caller MUST:
/// - remember `expected_ack_hash` to recognise the server's post-ACK
///   (`room_post_ack_hash`'s doc: `sha256(post_plaintext || client_pubkey)[0..4]`);
/// - advance its own high-water mark to `candidate_ts`
///   ([`PersistedRoomSession::record_sent_timestamp`]) so the NEXT call's
///   `last_room_ts` reflects this send, whether or not the ACK ever arrives
///   (the monotonic guard is about what this client has SENT, not what it
///   has had acknowledged).
#[allow(clippy::too_many_arguments)]
pub fn encode_room_post_checked(
    shared_secret: &[u8; 32],
    dest_hash: u8,
    src_hash: u8,
    candidate_ts: u32,
    last_room_ts: u32,
    text: &[u8],
    client_pubkey: &[u8; 32],
    scope: Option<&[u8; 16]>,
    out: &mut [u8],
) -> Result<(usize, [u8; 4]), RoomPostError> {
    if candidate_ts <= last_room_ts {
        return Err(RoomPostError::NonMonotonicTimestamp);
    }
    let payload_len = encode_room_post(
        shared_secret,
        dest_hash,
        src_hash,
        candidate_ts,
        0,
        text,
        &mut out[2..],
    );
    let text_len = text.len().min(MAX_POST_TEXT_LEN);
    let ack = room_post_ack_hash(candidate_ts, 0, &text[..text_len], client_pubkey);
    let path_len = PathLen::new(2, 0).expect("(hash_size 2, 0 hops) is always a valid path_len");
    let n = crate::region_scope::assemble_flood_frame(
        scope,
        out,
        PayloadType::TxtMsg,
        path_len,
        payload_len,
    );
    Ok((n, ack))
}

// ── Keep-alive: Phase C "keep-alive scheduler" ──────────────────────────────

/// Build the outer `[header][path_len][path bytes...]` prefix for a frame
/// this client sends straight to a room server over its learned `out_path` —
/// the ONLY route a room server ever answers a `REQ_TYPE_KEEP_ALIVE` over
/// (`MyMesh.cpp:536`, `packet->isRouteDirect()`). `out_path` is 1-byte-hash
/// encoded (matches [`RoomLoginOutcome::out_path`]/[`RoomExtra::out_path`]'s
/// own convention — the path a `decode_path_return` PATH-return taught this
/// client). Returns `None` only if `out_path` is longer than 63 hops
/// (`PathLen`'s own range).
///
/// **An EMPTY `out_path` is a valid route, not a missing one**
/// (`meshcadet-room-notify-suppression-full-enumeration-fix`): a zero-hop
/// path means the room server is this device's direct radio neighbour, and
/// `RouteType::Direct` with a 0-hop `path_len` is precisely how MeshCore
/// addresses one — the same shape this module's own flood frames already
/// emit for their (differently-routed) 0-hop `path_len` byte. This function
/// used to reject it as "nothing learned yet", which is a question it cannot
/// answer from the path bytes alone; the caller owns that gate now
/// ([`PersistedRoomSession::has_route`]) and must still re-flood the
/// `ANON_REQ` login to relearn a route it does not have, per this module's
/// `encode_room_login_frame`.
pub fn encode_room_direct_prefix(
    payload_type: PayloadType,
    out_path: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let path_len = PathLen::new(1, u8::try_from(out_path.len()).ok()?)?;
    out[0] = Header::new(RouteType::Direct, payload_type).0;
    out[1] = path_len.0;
    let n = path_len.hop_count() as usize;
    out[2..2 + n].copy_from_slice(&out_path[..n]);
    Some(2 + n)
}

/// Generous upper bound on [`encode_room_keep_alive_frame`]'s output: the
/// direct-route prefix's worst case (`2 + MAX_PATH_SIZE`) plus the keep-alive
/// DM envelope's own worst case (`2 + 2 + ceil_16(9)` = 20).
pub const MAX_KEEP_ALIVE_FRAME_LEN: usize = 2 + MAX_PATH_SIZE + 20;

/// Encode a full route-direct keep-alive frame — Phase C's periodic
/// liveness/backlog-depth probe. **Route-direct is a hard prerequisite**
/// (`encode_room_direct_prefix`'s doc): this frame is never flood-routed,
/// because the server ignores a flooded keep-alive outright
/// (`MyMesh.cpp:536`). Returns `None` (writes nothing) only on an
/// out-of-range path (over 63 hops) — an EMPTY `out_path` encodes fine, as a
/// 0-hop direct frame to a neighbouring server; whether a route is known at
/// all is the caller's gate ([`PersistedRoomSession::has_route`]), not this
/// encoder's, and a caller with no route must re-flood the login instead of
/// calling here.
///
/// `force_since`, passed straight through to [`encode_keep_alive`], recovers
/// a stalled sync by force-updating the server's view of this client's
/// `sync_since`; pass `0` to leave it untouched.
#[allow(clippy::too_many_arguments)]
pub fn encode_room_keep_alive_frame(
    shared_secret: &[u8; 32],
    dest_hash: u8,
    src_hash: u8,
    out_path: &[u8],
    timestamp: u32,
    force_since: u32,
    out: &mut [u8],
) -> Option<usize> {
    let prefix_len = encode_room_direct_prefix(PayloadType::Req, out_path, out)?;
    let n = encode_keep_alive(
        shared_secret,
        dest_hash,
        src_hash,
        timestamp,
        force_since,
        &mut out[prefix_len..],
    );
    Some(prefix_len + n)
}

// ── Keep-alive: reconnect-stall detector ────────────────────────────────────
//
// The gap this closes: `out_path` is only ever zeroed at init/decode — there
// is no ACK-timeout handler and no failure counter anywhere upstream of this
// module, so a repeater/topology change that leaves the persisted `out_path`
// stale-but-nonzero keeps getting route-directed down a dead route forever.
// The `!has_route()` re-flood-login branch this scheduler already has
// (`encode_room_login_frame`'s doc) never fires, and the session stalls
// until reboot — corroborated by this module's own "a client that fails to
// ACK stalls its own sync permanently" doc and the M1 checkpoint's "stalled
// until reboot" finding. [`RoomKeepAliveStall`] is the missing failure
// counter: `firmware::main`'s scheduler feeds it one bool per tick (was the
// PRIOR tick's `pending_keep_alive_ack` still outstanding?) and it decides
// when the session has had enough chances to recover on its own.

/// Consecutive missed keep-alive ACKs [`RoomKeepAliveStall`] tolerates before
/// concluding a client's `out_path` is dead — a topology/repeater change,
/// not just one dropped frame on an otherwise-live route.
///
/// **N=2**: a single miss is exactly what ordinary LoRa frame loss looks
/// like on a route that is otherwise fine — invalidating `out_path` on that
/// alone would spuriously re-flood (costing every relaying node airtime,
/// unlike a route-direct keep-alive) on routine link noise. A SECOND
/// consecutive miss is the discriminator: back-to-back failures are no
/// longer explainable as one unlucky frame — the route itself stopped
/// working.
///
/// **Correction (`meshcadet-room-reflood-login-backoff`, FINDING C):** this
/// doc used to claim the second miss lands "a full
/// `ROOM_KEEP_ALIVE_INTERVAL_MS` (5 minutes) later", costing "~10 minutes
/// worst-case to detect-and-recover". That was already false the moment
/// `meshcadet-room-session-state-to-ui`'s F2 fix shipped: `firmware::main`'s
/// scheduler ticks every `ROOM_DRAINING_KEEP_ALIVE_INTERVAL_MS` (15 s), not
/// the routine 5-minute cadence, for as long as
/// [`RoomSyncPhase::is_draining`] stays true — and it stays true forever
/// against an offline/decommissioned room server, since a keep-alive ACK is
/// its only closer. Two misses 15 s apart is exactly the kind of ordinary,
/// closely-spaced frame loss this constant's N=2 exists to TOLERATE, not
/// treat as proof of a dead route — so a healthy-but-noisy link can
/// spuriously invalidate `out_path` under the draining cadence.
///
/// This is now a bounded, self-healing cost rather than an unbounded one:
/// the `!has_route()` re-flood-login branch this invalidation falls
/// through to no longer shares the draining cadence at all (see
/// [`room_reflood_interval_ms`]'s doc for FINDING B, the SEV1 this mission
/// actually fixes) — a spurious invalidation costs exactly one extra flood
/// re-login, which a healthy room's server answers immediately, resetting
/// this counter right back via the same reply. Making detection itself
/// elapsed-time-based (so the rationale above holds unchanged under ANY
/// cadence, not just the routine one) remains open — tracked, not required
/// by this mission's fix.
pub const KEEP_ALIVE_STALL_THRESHOLD: u8 = 2;

/// Reconnect-stall detector: counts consecutive keep-alive ticks whose PRIOR
/// tick's ACK never arrived, and — once [`KEEP_ALIVE_STALL_THRESHOLD`] is
/// reached — zeroes a session's `out_path_len` so the caller's very next
/// tick falls onto the re-flood-login branch (clean relearn) instead of
/// route-directing another keep-alive down the same dead path.
///
/// Reset conditions mirror the server's own `push_failures` reset
/// conditions (see [`KEEP_ALIVE_STALL_THRESHOLD`]'s doc): a successful
/// keep-alive ACK, an inbound post, or a fresh login should all call
/// [`Self::reset`] — never let a miss streak from a stale interaction carry
/// into a freshly-proven-live session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RoomKeepAliveStall {
    missed: u8,
}

impl RoomKeepAliveStall {
    /// A fresh detector — no misses counted yet.
    pub const fn new() -> Self {
        Self { missed: 0 }
    }

    /// Current consecutive-miss count (test/diagnostic visibility only —
    /// callers drive behaviour through [`Self::on_tick`]/[`Self::reset`],
    /// never by inspecting this directly).
    pub fn missed(&self) -> u8 {
        self.missed
    }

    /// Clear the miss streak — call on any evidence the session is live
    /// (see this type's doc for the three reset conditions).
    pub fn reset(&mut self) {
        self.missed = 0;
    }

    /// Record one keep-alive scheduler tick. `ack_outstanding` is whether
    /// the PRIOR tick's `pending_keep_alive_ack` was still `Some` (i.e.
    /// never ACKed) at the moment this tick fires; a tick with nothing
    /// outstanding (the routine case — the prior keep-alive was ACKed
    /// in time, or none had been sent yet) is a no-op that leaves the
    /// counter untouched.
    ///
    /// Returns `true` the moment the miss streak reaches
    /// [`KEEP_ALIVE_STALL_THRESHOLD`] — at which point the session's route
    /// has ALREADY been invalidated ([`PersistedRoomSession::invalidate_route`])
    /// and the counter reset to 0 (a clean slate for whatever session the
    /// relearn produces next) — `false` otherwise.
    pub fn on_tick(&mut self, ack_outstanding: bool, session: &mut PersistedRoomSession) -> bool {
        if !ack_outstanding {
            return false;
        }
        self.missed = self.missed.saturating_add(1);
        if self.missed >= KEEP_ALIVE_STALL_THRESHOLD {
            // Both halves of the route state, never just the hop bytes: on a
            // zero-hop route those bytes are ALREADY empty, so zeroing them
            // alone would leave `has_route()` stuck true and the caller's
            // re-flood branch permanently unreachable — see
            // `PersistedRoomSession::route_known`'s doc.
            session.invalidate_route();
            self.missed = 0;
            true
        } else {
            false
        }
    }
}

/// Whether `firmware::main`'s keep-alive scheduler tick may encode and send
/// a NEW keep-alive this tick — which, on success, overwrites
/// `RoomRuntime::pending_keep_alive_ack` with the new frame's expected
/// `ack_hash`.
///
/// `ack_outstanding` is `room.pending_keep_alive_ack.is_some()` at the top
/// of this tick: a PRIOR keep-alive whose ack has not yet arrived. Sending
/// (and thus overwriting) while that is still `true` — the pre-fix
/// behaviour — discards the prior keep-alive's expected `ack_hash` before a
/// legitimately late (but still valid) reply can possibly match it: the
/// single `Option<[u8; 4]>` slot can only ever remember ONE expected hash,
/// so the moment it is overwritten, an inbound ACK for the frame it
/// replaced falls through every room's `pending_keep_alive_ack` check in
/// `handle_ack` and logs as an unmatched "ACK received (no pending DM)"
/// instead of resetting [`RoomKeepAliveStall`] and (if it carries a
/// nonzero-to-zero unsynced-count transition) closing Phase D's drain
/// window.
///
/// This must NOT be conflated with [`RoomKeepAliveStall::on_tick`]'s own
/// miss-counting: that call still happens unconditionally on every tick
/// while `ack_outstanding` — it is what eventually invalidates the route
/// after [`KEEP_ALIVE_STALL_THRESHOLD`] consecutive misses, at which point
/// the caller's `out_path` is already zeroed and it `continue`s straight to
/// the re-flood branch, never reaching this decision at all in that same
/// tick. This function governs only the OTHER, still-tolerated case: one
/// (or more, up to the threshold) miss(es) that have NOT yet invalidated
/// the route — the scheduler should simply wait for the outstanding ack (or
/// for the stall detector to give up on it), not clobber it with a second
/// in-flight request.
pub fn keep_alive_tick_should_send(ack_outstanding: bool) -> bool {
    !ack_outstanding
}

// ── Notification-suppression parity: Phase D ────────────────────────────────

/// What a caller should do about one incoming room post, per
/// [`RoomSyncPhase`]'s classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomNotification {
    /// Currently draining the post-login backlog: suppress any per-post
    /// notification/badge increment. Silently folded into the eventual
    /// [`RoomNotification::Aggregate`] the drain window's close will emit.
    None,
    /// The drain window just closed (a keep-alive ACK reported the unsynced
    /// count reached 0): fire exactly ONE aggregate notification for the
    /// whole backlog just absorbed. `count` is how many genuinely new posts
    /// (post-dedup) were folded in — `0` never reaches the caller (see
    /// [`RoomSyncPhase::on_keep_alive_ack`]'s doc: nothing drained, nothing
    /// to announce).
    Aggregate { count: u32 },
    /// Not draining: this is a live post, full parity with the channel
    /// notification path (fire it exactly like `IncomingGroupMsg`).
    Live,
}

/// Per-room session-phase tracker driving Phase D's notification
/// classification — **by session phase, not post count or a timer** (the
/// parent Objective's own non-negotiable: a count/timer heuristic
/// misclassifies a live post that arrives during a slow-but-progressing
/// drain). A sync-drain window opens the moment a room session starts (a
/// fresh boot always needs to reconfirm whether backlog remains) and closes
/// only when a keep-alive ACK's unsynced-count byte reports `0` — never on a
/// post count reaching some threshold.
///
/// **`meshcadet-room-drain-window-never-closes-no-notify`'s correction:**
/// the window's *normal* closer is still purely phase-driven, exactly as
/// above — but that closer is a keep-alive ACK, and a keep-alive is only
/// ever SENT once this client has a learned `out_path` (route-direct is a
/// hard prerequisite — see [`encode_room_keep_alive_frame`]'s doc). A room
/// whose login round-trip never completes (the server's PATH-return reply
/// never lands — HIL capture, 2026-07-29: `out_path` still unlearned after
/// repeated re-flood attempts, tens of seconds apart, with posts still
/// arriving the whole time) never sends a single keep-alive, so the ONLY
/// event that can ever close the window never happens — the window is open
/// forever, not "bounded, seconds-scale" as `meshcadet-room-notification-
/// parity` assumed. [`DRAIN_WINDOW_STALL_TIMEOUT_MS`] is the escape hatch:
/// an elapsed-time bound checked ONLY against the time since the window
/// opened or last showed genuine evidence the closing round-trip is alive (a
/// keep-alive ACK — [`Self::on_keep_alive_ack`] — with ANY unsynced_count,
/// not just `0`). A post landing while the bound is exceeded force-closes
/// the window right there, folding itself into the flushed aggregate —
/// this is deliberately NOT the same thing the parent's non-negotiable
/// forbade: that was about misclassifying a post during backlog that IS
/// draining (evidenced by keep-alive round-trips actually happening, however
/// slowly); a keep-alive ACK — of any count — keeps resetting the bound, so
/// a legitimately large, legitimately slow backlog is never force-closed as
/// long as its closing mechanism is provably still alive. Only a round-trip
/// that never even starts trips this.
///
/// **`meshcadet-room-post-no-notification`'s correction:** the escape hatch
/// above is a *blind* elapsed-time bound — it has no visibility into
/// whatever else the session already knows about the closer's health. HIL
/// evidence, 2026-07-29: a room whose `out_path` keeps getting learned (a
/// flood-routed re-login succeeds every cycle — `login complete` logs
/// repeatedly) but whose route-direct keep-alive keeps going unanswered
/// cycles through [`RoomKeepAliveStall`]'s 2-consecutive-miss invalidation
/// roughly every 30 seconds, forever, without the 5-minute stall bound
/// above ever hearing about it — see [`Self::note_closer_failed`], called
/// the instant that invalidation fires, for why the bound's own "many
/// re-flood attempts will have gone out by 5 minutes" justification does
/// not hold for this failure mode and how the fix folds the stronger
/// signal in.
///
/// **`meshcadet-room-notify-suppression-full-enumeration-fix`'s correction —
/// the design one.** Every bound above is measured against the CLOSER's
/// health, and every one of them is reset by evidence the closer is alive.
/// That makes the user-visible guarantee — "how long can a post I can already
/// see on screen sit with no badge, tone or blink?" — conditional on a
/// mechanism the user never sees, and four prior missions each closed exactly
/// one way that mechanism can fail while the next one out reproduced the
/// identical symptom. Two arms survived them all:
///   1. No keep-alive is EVER sent (the zero-hop-route defect —
///      [`PersistedRoomSession::route_known`]), so neither
///      [`Self::on_keep_alive_ack`] nor [`Self::note_closer_failed`] can ever
///      run and the post waits out the full blind
///      [`DRAIN_WINDOW_STALL_TIMEOUT_MS`] — 5 minutes, the HIL symptom.
///   2. The closer is perfectly HEALTHY and the window still never closes: a
///      server that keeps ACKing a nonzero `unsynced_count` resets
///      `last_progress_ms` on every ACK, so [`Self::is_stalled`] never trips
///      and suppression is unbounded — with no defect in the closer at all.
///
/// [`DRAIN_SUPPRESSION_CEILING_MS`] is the answer to both, and to the class:
/// a hard wall-clock ceiling measured from the FIRST post this window
/// suppressed, that NOTHING resets — not an ACK, not a login, not a relearn.
/// It makes the notification guarantee unconditional on the closer, which is
/// what "stop adding a fifth closer" has to mean in code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomSyncPhase {
    draining: bool,
    drained_count: u32,
    /// `uptime_ms()`-scale timestamp of window-open, or of the most recent
    /// keep-alive ACK (any unsynced_count) — the last moment the window's
    /// closing round-trip was proven alive. See this type's doc.
    last_progress_ms: u64,
    /// Set by [`Self::note_closer_failed`], cleared the moment either the
    /// window force-closes on the next post or the closer proves itself
    /// alive again (any keep-alive ACK, via [`Self::on_keep_alive_ack`]). A
    /// dedicated flag rather than back-dating `last_progress_ms` by
    /// `DRAIN_WINDOW_STALL_TIMEOUT_MS`: `now_ms` is `uptime_ms()`-scale and
    /// can be smaller than the timeout itself soon after boot, where
    /// `saturating_sub` would silently floor at `0` and fail to force an
    /// early close — a flag has no such underflow.
    closer_failed: bool,
    /// `uptime_ms()`-scale timestamp of the FIRST post this open window
    /// suppressed (the `drained_count` 0 -> 1 transition), or `None` while
    /// nothing has been absorbed yet.
    ///
    /// The anchor for [`DRAIN_SUPPRESSION_CEILING_MS`], and deliberately the
    /// one piece of this struct's state that NOTHING resets while the window
    /// stays open — not [`Self::on_keep_alive_ack`] (the arm that makes a
    /// healthy-closer session suppress forever), not a relearn, not a
    /// re-login. It is cleared only when the window actually closes, i.e.
    /// when the aggregate it is bounding has been fired (or there was
    /// nothing to fire). See this type's doc.
    first_suppressed_ms: Option<u64>,
}

/// How long [`RoomSyncPhase`] tolerates a drain window with zero evidence
/// its closing round-trip (a keep-alive ACK) is alive before force-closing
/// it on the next post, rather than absorbing posts into a pending aggregate
/// that may now never flush. Deliberately on the same scale as this
/// firmware's other "give the reconnect machinery a real chance, then stop
/// waiting" bounds — `ROOM_KEEP_ALIVE_INTERVAL_MS` (the routine cadence) and
/// `ROOM_REFLOOD_BACKOFF_CEILING_MS` both top out at 5 minutes; by then a
/// login round-trip that was ever going to complete on its own almost
/// certainly already has (many re-flood attempts, at the tight draining
/// cadence, will have gone out).
pub const DRAIN_WINDOW_STALL_TIMEOUT_MS: u64 = 300_000;

/// The hard ceiling on how long a post that has already been rendered can sit
/// with NO badge, tone or blink — measured from the first post the open drain
/// window suppressed ([`RoomSyncPhase::first_suppressed_ms`]), and reset by
/// nothing at all.
///
/// This is the answer to "is the drain-window design itself the defect?"
/// (`meshcadet-room-notify-suppression-full-enumeration-fix`, open question
/// 4) after four single-trigger fixes to that design failed on hardware. It
/// is NOT a fifth closer for [`DRAIN_WINDOW_STALL_TIMEOUT_MS`]: that bound
/// and its three closers all ask "is the round-trip that would close this
/// window still alive?", and every one of them is reset by evidence that it
/// is. This one never asks. Suppression is a UX optimisation — fold a
/// post-login backlog into one notification instead of N — and an
/// optimisation may not cost correctness beyond a fixed, provable bound. Past
/// this bound the aggregate fires with whatever it has and the window closes;
/// anything still arriving afterwards is classified [`RoomNotification::Live`],
/// i.e. the worst case degrades to exactly the channel path's behaviour.
///
/// **Size (60 s).** Four times `firmware::main`'s
/// `ROOM_DRAINING_KEEP_ALIVE_INTERVAL_MS` (15 s), the cadence at which a
/// healthy draining session polls its own closer — so three consecutive
/// missed keep-alive round-trips still fall inside it and a genuinely
/// progressing drain is never truncated by it in practice. Well below
/// [`DRAIN_WINDOW_STALL_TIMEOUT_MS`] (5 min), which stays exactly as it was
/// for the closer-health question it actually answers. `firmware::main` holds
/// a compile-time assertion tying it to that 15 s cadence, so a future
/// cadence change cannot silently invalidate this rationale.
pub const DRAIN_SUPPRESSION_CEILING_MS: u64 = 60_000;

impl RoomSyncPhase {
    /// A fresh room session, right after login: the drain window starts
    /// open — the client cannot yet know whether it has any backlog until a
    /// keep-alive ACK confirms zero. `now_ms` seeds [`Self::last_progress_ms`]
    /// so [`DRAIN_WINDOW_STALL_TIMEOUT_MS`] is measured from window-open, not
    /// from some caller-independent epoch.
    pub const fn new_after_login(now_ms: u64) -> Self {
        Self {
            draining: true,
            drained_count: 0,
            last_progress_ms: now_ms,
            closer_failed: false,
            first_suppressed_ms: None,
        }
    }

    /// Reopen the drain window on a COMPLETED login — boot's first login and
    /// every later stall-triggered relearn alike. Equivalent to
    /// [`Self::new_after_login`] (a completed login is, semantically, always
    /// "we don't yet know whether this session is caught up" — the exact
    /// condition that constructor already encodes).
    ///
    /// **The bug this closes
    /// (`meshcadet-room-inbound-still-dead-after-two-fixes`, the mechanism
    /// behind Lead A).** Before this method existed, `RoomSyncPhase` was
    /// constructed via [`Self::new_after_login`] exactly ONCE, at
    /// `firmware::main`'s `RoomRuntime` construction (boot), and never
    /// again. `firmware::main`'s keep-alive scheduler reads
    /// [`Self::is_draining`] to choose between the tight
    /// `ROOM_DRAINING_KEEP_ALIVE_INTERVAL_MS` (15 s) cadence and the
    /// 5-minute `ROOM_KEEP_ALIVE_INTERVAL_MS` routine cadence
    /// (`room_keep_alive_interval_ms`). Two consecutive missed keep-alive
    /// round trips invalidate the route
    /// (`RoomKeepAliveStall::on_tick`) and call [`Self::note_closer_failed`],
    /// which the very NEXT `on_scheduler_tick` — fired unconditionally on
    /// every main-loop pass, ~5 ms apart, well before the relearn this same
    /// invalidation triggers can even complete — force-closes via
    /// [`Self::must_close`]/[`Self::is_stalled`] treating `closer_failed` as
    /// an immediate (not merely elapsed-time) signal. `draining` therefore
    /// flips to `false` within one scheduler tick of the FIRST reconnect
    /// cycle of a session's uptime, and — with nothing left to ever call
    /// [`Self::new_after_login`] again — stays `false` for the rest of that
    /// boot, even once the very next login succeeds seconds later. The
    /// keep-alive cadence silently balloons from 15 s to 5 min at that
    /// point, which is why two independent HIL captures
    /// (`b04e53b` and its predecessor `f12cab1`) each show exactly ONE
    /// scheduled keep-alive send in their ~80-90 s capture windows despite a
    /// completed relearn partway through: the very next send was due at the
    /// (still-15 s-cadenced) 15-second mark, but the collapse had already
    /// silently rescheduled it 5 minutes out. The "ACK received (no pending
    /// DM)" log lines both captures show are the FIRST (only) keep-alive's
    /// legitimately late reply, arriving after
    /// `RoomKeepAliveStall::on_tick`'s invalidation had already cleared
    /// `RoomRuntime::pending_keep_alive_ack` to `None` — not a hash-mismatch
    /// bug in [`crate::room_session`]'s ACK computation, which this method's
    /// regression coverage rules out directly.
    ///
    /// This is safe to call unconditionally on every completed login
    /// (`firmware::main::apply_room_login_outcome`'s call site does): the
    /// very first boot login just re-derives the same `draining: true` state
    /// `RoomRuntime`'s construction already seeded (a no-op difference in
    /// `last_progress_ms`'s anchor), and any progress a since-closed window
    /// had already accumulated (`drained_count`) has already been flushed by
    /// whichever closer force-closed it (`Self::note_closer_failed`'s or
    /// `Self::on_scheduler_tick`'s `take_aggregate` call) before a relogin
    /// can ever complete — there is nothing left to lose by reopening.
    pub const fn note_relogin(&mut self, now_ms: u64) {
        *self = Self::new_after_login(now_ms);
    }

    /// Whether the drain window is currently open.
    pub fn is_draining(&self) -> bool {
        self.draining
    }

    /// Whether the drain window has zero evidence its closing round-trip (a
    /// keep-alive ACK) is alive: either [`Self::note_closer_failed`]'s
    /// stronger, independent evidence already fired, or plain elapsed time
    /// since window-open/last-progress has crossed
    /// [`DRAIN_WINDOW_STALL_TIMEOUT_MS`].
    fn is_stalled(&self, now_ms: u64) -> bool {
        self.closer_failed
            || now_ms.saturating_sub(self.last_progress_ms) >= DRAIN_WINDOW_STALL_TIMEOUT_MS
    }

    /// Whether the window has held a suppressed post longer than
    /// [`DRAIN_SUPPRESSION_CEILING_MS`] — the closer-independent half of
    /// [`Self::must_close`]. `false` while nothing has been suppressed yet:
    /// an idle open window costs the user nothing and has nothing to flush.
    fn suppressed_too_long(&self, now_ms: u64) -> bool {
        match self.first_suppressed_ms {
            Some(first) => now_ms.saturating_sub(first) >= DRAIN_SUPPRESSION_CEILING_MS,
            None => false,
        }
    }

    /// Whether this window must close NOW: either its closer is provably
    /// dead ([`Self::is_stalled`]) or it has suppressed a post for longer
    /// than the user-facing ceiling allows ([`Self::suppressed_too_long`]).
    /// Shared by every closer these bounds feed —
    /// [`Self::on_post_received`] (event-triggered) and
    /// [`Self::on_scheduler_tick`] (event-INDEPENDENT) — so the two can never
    /// drift on what "must close" means.
    fn must_close(&self, now_ms: u64) -> bool {
        self.is_stalled(now_ms) || self.suppressed_too_long(now_ms)
    }

    /// Close the window and take whatever the pending aggregate holds, plus
    /// `extra` (0 or 1) more posts. The ONE place any of the three closers'
    /// state is torn down, so no future closer can forget a field: the
    /// window shuts, both closer-health flags clear, and the suppression
    /// ceiling's anchor is released for the next window.
    fn take_aggregate(&mut self, extra: u32) -> u32 {
        self.draining = false;
        self.closer_failed = false;
        self.first_suppressed_ms = None;
        let count = self.drained_count.saturating_add(extra);
        self.drained_count = 0;
        count
    }

    /// Force-close a window that [`Self::must_close`] says can wait no
    /// longer, folding `extra` (0 or 1) more posts into the final aggregate
    /// on top of whatever `drained_count` already held. Callers must have
    /// already confirmed `self.draining`.
    fn force_close(&mut self, extra: u32) -> RoomNotification {
        RoomNotification::Aggregate {
            count: self.take_aggregate(extra),
        }
    }

    /// Classify one genuinely-new incoming post (a dedup HIT must never
    /// reach this — see [`Self::on_push_outcome`], the call site this exists
    /// to keep in lockstep with dedup).
    fn on_post_received(&mut self, now_ms: u64) -> RoomNotification {
        if !self.draining {
            return RoomNotification::Live;
        }
        if self.must_close(now_ms) {
            // The closing round-trip has shown no sign of life for the
            // whole stall timeout — or independent evidence
            // ([`Self::note_closer_failed`]) already proved it dead sooner,
            // or an earlier post has now been suppressed past
            // [`DRAIN_SUPPRESSION_CEILING_MS`]: stop waiting. Force-close
            // right here, folding THIS post into the aggregate that finally
            // flushes — see this type's doc.
            return self.force_close(1);
        }
        // First post this window suppresses: start the ceiling's clock. Only
        // ever set on the 0 -> 1 transition, and never reset while the
        // window stays open — that is the whole point of the bound.
        if self.first_suppressed_ms.is_none() {
            self.first_suppressed_ms = Some(now_ms);
        }
        self.drained_count += 1;
        RoomNotification::None
    }

    /// Periodic, EVENT-INDEPENDENT re-evaluation of both bounds
    /// ([`Self::must_close`]) —
    /// `meshcadet-room-drain-window-out-path-never-learned-fix`. Both
    /// [`Self::on_post_received`] and [`Self::note_closer_failed`] are only
    /// ever reached from the inside of a handler for some OTHER event (a
    /// post arriving, a keep-alive-stall detection that itself needs a
    /// learned `out_path` to run at all — see [`Self::note_closer_failed`]'s
    /// doc). A session whose `out_path` is never learned sends no keep-alive
    /// and, if it absorbs exactly one post with no successor, never re-hits
    /// either closer again — the stall bound is checked once, at that one
    /// post's arrival, and then never again for any reason.
    ///
    /// A caller (`firmware::main`'s dispatcher loop) invokes this on ITS OWN
    /// cadence — every scheduler pass, independent of whether a post,
    /// keep-alive, or anything else has happened — so a pending non-empty
    /// backlog eventually force-closes and flushes even when nothing else
    /// ever triggers it ("independent" must mean "re-evaluated on its own
    /// periodic tick," not just "reachable from more event handlers").
    ///
    /// It is also the ONLY closer that can honour
    /// [`DRAIN_SUPPRESSION_CEILING_MS`] on the case that ceiling exists for —
    /// a single suppressed post with no successor — since every other closer
    /// needs an event that failure mode is defined by never producing.
    ///
    /// Returns `None` whenever there's nothing to report: the window is
    /// already closed, still has live evidence of a working closer and
    /// nothing suppressed too long, or closed with nothing actually drained
    /// (nothing to announce — mirrors [`Self::on_keep_alive_ack`]'s
    /// "`count == 0` never reaches the caller" contract). Idempotent to call
    /// every tick regardless.
    pub fn on_scheduler_tick(&mut self, now_ms: u64) -> Option<RoomNotification> {
        if !self.draining || !self.must_close(now_ms) {
            return None;
        }
        match self.force_close(0) {
            RoomNotification::Aggregate { count: 0 } => None,
            notification => Some(notification),
        }
    }

    /// The single call site a caller's push handler should use: feeds a
    /// [`RoomPushOutcome`] straight in, so the dedup rule and the
    /// notification-suppression rule can never drift apart. A duplicate
    /// (`entry: None` — a room-server retry of a post already in history)
    /// is not counted or classified at all: it must still be ACKed
    /// unconditionally (`handle_room_push`'s doc), but it must never inflate
    /// the drain aggregate's count or fire a live notification — a re-drain
    /// after reboot must not duplicate history OR re-notify. `now_ms` is
    /// this call's `uptime_ms()`-scale timestamp — see [`Self::on_post_received`].
    pub fn on_push_outcome(&mut self, outcome: &RoomPushOutcome, now_ms: u64) -> RoomNotification {
        if outcome.entry.is_none() {
            return RoomNotification::None;
        }
        self.on_post_received(now_ms)
    }

    /// Feed a keep-alive ACK's unsynced-count byte in. If the drain window
    /// was open and this count reports `0`, closes it and returns the
    /// aggregate notification to fire — `None` if either the window was
    /// already closed, the count is still nonzero (still draining, however
    /// slowly), or the window closed with nothing actually drained (nothing
    /// to announce). Any ACK received while still draining — regardless of
    /// `unsynced_count` — is proof the closing round-trip is alive, so it
    /// always resets [`DRAIN_WINDOW_STALL_TIMEOUT_MS`]'s clock
    /// (`last_progress_ms = now_ms`), even on the `unsynced_count != 0`
    /// branch that otherwise returns `None` — and, for the same reason,
    /// clears any pending [`Self::note_closer_failed`] flag: a keep-alive
    /// ACK that actually arrived directly contradicts whatever earlier
    /// evidence claimed the closer was dead.
    ///
    /// It does NOT touch [`Self::first_suppressed_ms`], deliberately: proof
    /// that the closer is alive is not proof that the user has been told
    /// anything, and a server that keeps ACKing a nonzero `unsynced_count`
    /// forever is exactly how a HEALTHY closer suppresses a post
    /// indefinitely. [`DRAIN_SUPPRESSION_CEILING_MS`] is the bound on that
    /// arm and nothing here may reset it.
    pub fn on_keep_alive_ack(
        &mut self,
        unsynced_count: u8,
        now_ms: u64,
    ) -> Option<RoomNotification> {
        if !self.draining {
            return None;
        }
        self.last_progress_ms = now_ms;
        self.closer_failed = false;
        if unsynced_count != 0 {
            return None;
        }
        match self.take_aggregate(0) {
            0 => None,
            count => Some(RoomNotification::Aggregate { count }),
        }
    }

    /// Mark [`DRAIN_WINDOW_STALL_TIMEOUT_MS`]'s bound as already exceeded —
    /// call the moment INDEPENDENT, STRONGER evidence proves the window's
    /// only closer (a keep-alive ACK) has failed, rather than making the
    /// drain window wait out the full bound from scratch with no visibility
    /// into that evidence.
    ///
    /// [`RoomKeepAliveStall`] invalidating `out_path` (two consecutive
    /// missed keep-alive round trips) is exactly that evidence — and
    /// [`DRAIN_WINDOW_STALL_TIMEOUT_MS`]'s own doc justifies its 5-minute
    /// size on an assumption this call corrects for: "by then... many
    /// re-flood attempts, at the tight draining cadence, will have gone
    /// out" — i.e. the reflood backoff will have escalated toward its own
    /// ceiling, so 5 minutes buys many varied-interval retries. That
    /// assumption silently fails for the failure mode
    /// `meshcadet-room-post-no-notification`'s HIL capture pinned: a room
    /// whose flood-routed LOGIN keeps succeeding (a fresh `login complete`
    /// on every relearn) while only the SUBSEQUENT route-direct KEEP-ALIVE
    /// fails resets the reflood backoff to its floor
    /// (`apply_room_login_outcome`'s "successful login reply is one of the
    /// reflood backoff's two reset conditions") on every cycle — the
    /// backoff never escalates, "many re-flood attempts... will have gone
    /// out" never becomes true, and the drain window sits suppressed for
    /// the full 5 minutes despite the system already knowing, within one
    /// ~30s relearn cycle, that its closer is stuck.
    ///
    /// **`meshcadet-room-post-still-no-notify-hil`'s correction:** the fix
    /// above still deferred the actual force-close to "the NEXT post" —
    /// fine as long as one eventually arrives, but the HIL capture that
    /// motivates this correction sent exactly ONE post ("Test 6") and nothing
    /// after it. That post had already been silently folded into
    /// [`Self::drained_count`] (`RoomNotification::None`, correctly, since
    /// the closer's failure hadn't been detected yet at the moment it
    /// arrived) by the time this method ran a beat later — and with no
    /// second post ever coming in to trigger [`Self::on_post_received`]'s
    /// force-close branch, that one absorbed post sat folded into a pending
    /// aggregate that could now never flush: badge/tone/blink lost, not
    /// merely delayed. A backlog already known to be non-empty at the exact
    /// moment its closer is confirmed dead has nothing left to wait for —
    /// flush it right here instead of gambling on a "next post" that may
    /// never come. If nothing has been absorbed yet (`drained_count == 0`),
    /// there is nothing to flush and the prior behavior is unchanged: set
    /// the flag and let the next post force-close through
    /// [`Self::on_post_received`] — or, if `out_path` is never learned at
    /// all and no post ever arrives to force it, [`Self::on_scheduler_tick`]'s
    /// periodic, event-independent re-evaluation
    /// (`meshcadet-room-drain-window-out-path-never-learned-fix`) — exactly
    /// as before this correction.
    ///
    /// Deliberately sets a flag (in the nothing-to-flush case) rather than
    /// back-dating `last_progress_ms` by subtracting
    /// [`DRAIN_WINDOW_STALL_TIMEOUT_MS`] (which underflows to a no-op via
    /// `saturating_sub` whenever `now_ms` is still smaller than the timeout
    /// itself — always true soon after boot, exactly the window this needs
    /// to cover). A no-op if the window is already closed.
    pub fn note_closer_failed(&mut self) -> Option<RoomNotification> {
        if !self.draining {
            return None;
        }
        self.closer_failed = true;
        if self.drained_count == 0 {
            // Nothing absorbed yet — nothing to announce. Leave the window
            // open; the next post force-closes it via `on_post_received`,
            // unchanged from before this correction.
            return None;
        }
        // A backlog is already sitting folded into the pending aggregate,
        // and the closer that was ever going to flush it is now confirmed
        // dead: flush it now rather than deferring to a next post that may
        // never arrive.
        Some(RoomNotification::Aggregate {
            count: self.take_aggregate(0),
        })
    }
}

/// Selects which cadence a room's keep-alive scheduler tick should gate on,
/// given whether a keep-alive has EVER been sent for this session
/// (`last_keep_alive_ms == 0` — `main.rs`'s `RoomRuntime::last_keep_alive_ms`
/// doc: `0` is the "never yet" sentinel, set to a real, necessarily-nonzero
/// `uptime_ms()` reading the first time a tick actually fires) and whether
/// [`RoomSyncPhase::is_draining`] is still true.
///
/// F2 of `meshcadet-room-session-state-to-ui`'s Objective: a single
/// `routine_interval_ms` gate compared against a `last_keep_alive_ms: 0`
/// sentinel and a same-scale `now_ms` (both `uptime_ms()`-based) means the
/// FIRST keep-alive of every boot doesn't fire until a full
/// `routine_interval_ms` of uptime has elapsed — up to 5 minutes with
/// `firmware::main::ROOM_KEEP_ALIVE_INTERVAL_MS`'s 300_000 ms cadence — even
/// though [`RoomSyncPhase::new_after_login`] starts `draining: true` and its
/// ONLY closer ([`RoomSyncPhase::on_keep_alive_ack`]) needs a keep-alive ACK
/// to ever run. Every room push absorbed in that window is silently folded
/// into an aggregate that then sits unfired for however much of the 5
/// minutes remains, no matter how quickly the actual backlog drained.
///
/// Three distinct cadences:
///   - `first_delay_ms`: gates the very first tick after login (detected via
///     the `last_keep_alive_ms == 0` sentinel) — short, so the scheduler
///     doesn't idle for a full `routine_interval_ms` while the login flood
///     is still routing back, but still long enough to give that flood a
///     realistic chance to land before this tick re-floods it again.
///   - `draining_interval_ms`: every tick after that while the drain window
///     is still open — must be polled far more often than the routine
///     cadence, since it is the only thing that can ever close that window.
///   - `routine_interval_ms`: the steady-state liveness cadence once the
///     drain window has closed — unchanged from before this fix.
pub fn room_keep_alive_interval_ms(
    last_keep_alive_ms: u64,
    is_draining: bool,
    first_delay_ms: u64,
    draining_interval_ms: u64,
    routine_interval_ms: u64,
) -> u64 {
    if last_keep_alive_ms == 0 {
        first_delay_ms
    } else if is_draining {
        draining_interval_ms
    } else {
        routine_interval_ms
    }
}

/// Cadence for `firmware::main`'s `!has_route()` re-flood-login
/// branch — **deliberately decoupled** from [`room_keep_alive_interval_ms`]
/// above. `meshcadet-room-reflood-login-backoff`'s FINDING B (this
/// function's whole reason to exist): that gate is
/// `ROOM_DRAINING_KEEP_ALIVE_INTERVAL_MS` (15 s) for as long as
/// [`RoomSyncPhase::is_draining`] stays true, and against an offline or
/// decommissioned room server it stays true FOREVER (a keep-alive ACK is
/// its only closer, and no ACK will ever arrive from a dead server) —
/// wiring the reflood branch to that same gate meant such a room re-flooded
/// a full `ANON_REQ` login every 15 s, forever, with no backoff and no cap.
/// A flood frame is rebroadcast by every relaying node in the mesh, so an
/// unbounded 15 s cadence is an airtime/regulatory-duty-cycle defect, not
/// merely a battery one.
///
/// Exponential backoff, entirely independent of the drain/routine cadence
/// above: `initial_ms` for the first reflood attempt of a "backoff epoch",
/// doubling on every further consecutive attempt, capped at `ceiling_ms`
/// (callers should pick a `ceiling_ms` at or above the routine keep-alive
/// cadence, so a permanently-dead room never re-floods more often than a
/// routine keep-alive would have anyway). `attempts` is the count of
/// reflood attempts already sent since the epoch began — `0` for the very
/// first attempt. The epoch resets (caller passes `attempts: 0` again) the
/// moment the session proves live again: a successful login reply
/// (`apply_room_login_outcome`) or an inbound push (`handle_room_push_frame`)
/// — the exact same two reset conditions [`RoomKeepAliveStall::reset`]'s doc
/// already documents for the OTHER failure counter this session tracks.
pub fn room_reflood_interval_ms(attempts: u32, initial_ms: u64, ceiling_ms: u64) -> u64 {
    // `attempts.min(32)` bounds the shift exponent well clear of `u64`'s 64
    // bits (a panic in a debug build, silently wrong in release) — backoff
    // is capped by `ceiling_ms` long before 32 doublings would ever matter.
    initial_ms
        .saturating_mul(1u64 << attempts.min(32))
        .min(ceiling_ms)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::identity::Identity;
    use protocol::room::{
        decode_keep_alive_ack, encode_anon_req_login, encode_room_post, keep_alive_ack_hash,
        room_post_ack_hash, RoomServerDouble,
    };

    fn make_pair() -> (Identity, Identity) {
        let client = Identity::from_seed([0x11u8; 32]);
        let server = Identity::from_seed([0x12u8; 32]);
        (client, server)
    }

    /// Login through the double via a *direct* `RESPONSE` datagram (as if the
    /// server already knew a route to us), then decode via this module's
    /// `decode_login_response_datagram`.
    fn login_direct(
        double: &mut RoomServerDouble,
        client: &Identity,
        server: &Identity,
        password: &[u8],
        ts: u32,
    ) -> RoomLoginOutcome {
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut anon_req = [0u8; 128];
        let n = encode_anon_req_login(
            &shared,
            server.pub_hash(),
            &client.pubkey,
            ts,
            0,
            password,
            &mut anon_req,
        );
        let mut reply_wire = [0u8; 64];
        let reply_len = double
            .handle_login(&anon_req[..n], &mut reply_wire)
            .expect("login must succeed");
        decode_login_response_datagram(&shared, &reply_wire[..reply_len]).unwrap()
    }

    // ── Login: encode ────────────────────────────────────────────────────────

    #[test]
    fn encode_room_login_frame_layout() {
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut out = [0u8; MAX_LOGIN_FRAME_LEN];
        let n = encode_room_login_frame(
            &shared,
            server.pub_hash(),
            &client.pubkey,
            1000,
            42,
            b"guest-pw",
            None,
            &mut out,
        );
        assert_eq!(
            out[0],
            Header::new(RouteType::Flood, PayloadType::AnonReq).0,
            "login frame must be flood-routed ANON_REQ"
        );
        assert_eq!(out[1], PathLen::new(2, 0).unwrap().0, "0-hop outbound path");
        assert_eq!(
            out[2],
            server.pub_hash(),
            "ANON_REQ dest_hash follows the header"
        );
        assert!(
            n > 2 + 33,
            "payload must carry the inline pubkey + HMAC + ciphertext"
        );
    }

    /// Byte-exact layout of a REGION-SCOPED room login (ADR-0015): the header
    /// becomes `TRANSPORT_FLOOD` and four transport-code bytes sit between it
    /// and `path_len`. The ANON_REQ payload itself must be identical to the
    /// unscoped form — only the outer framing changes.
    #[test]
    fn encode_room_login_frame_scoped_layout_is_byte_exact() {
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let key = protocol::region::region_key(b"seattle").unwrap();

        let mut unscoped = [0u8; MAX_LOGIN_FRAME_LEN];
        let n_unscoped = encode_room_login_frame(
            &shared,
            server.pub_hash(),
            &client.pubkey,
            1000,
            42,
            b"guest-pw",
            None,
            &mut unscoped,
        );
        let mut scoped = [0u8; MAX_LOGIN_FRAME_LEN];
        let n_scoped = encode_room_login_frame(
            &shared,
            server.pub_hash(),
            &client.pubkey,
            1000,
            42,
            b"guest-pw",
            Some(&key),
            &mut scoped,
        );

        let payload = &unscoped[2..n_unscoped];
        assert_eq!(
            n_scoped,
            n_unscoped + 4,
            "exactly the four code bytes are added"
        );
        assert_eq!(
            scoped[0],
            Header::new(RouteType::TransportFlood, PayloadType::AnonReq).0,
            "scoped login must be TRANSPORT_FLOOD, not FLOOD"
        );
        assert_eq!(
            &scoped[1..5],
            &protocol::region::scoped_transport_codes(&key, PayloadType::AnonReq as u8, payload),
            "[code0 lo, code0 hi, 0, 0] immediately after the header"
        );
        assert_ne!(
            scoped[1] | scoped[2],
            0,
            "code0 must never be the forbidden zero code"
        );
        assert_eq!(
            scoped[5],
            PathLen::new(2, 0).unwrap().0,
            "0-hop path_len after the codes"
        );
        assert_eq!(
            &scoped[6..n_scoped],
            payload,
            "ANON_REQ payload byte-identical"
        );
        assert_eq!(
            scoped[6],
            server.pub_hash(),
            "dest_hash still leads the payload"
        );
    }

    /// The region scope must NOT change a room post's ACK hash or DM envelope
    /// (both derive from the plaintext); only the outer framing moves.
    #[test]
    fn encode_room_post_scoped_layout_keeps_ack_and_envelope() {
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let key = protocol::region::region_key(b"bay-area").unwrap();

        let mut unscoped = [0u8; MAX_POST_FRAME_LEN];
        let (n_unscoped, ack_unscoped) = encode_room_post_checked(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            2000,
            1000,
            b"scoped post body",
            &client.pubkey,
            None,
            &mut unscoped,
        )
        .expect("unscoped post encodes");

        let mut scoped = [0u8; MAX_POST_FRAME_LEN];
        let (n_scoped, ack_scoped) = encode_room_post_checked(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            2000,
            1000,
            b"scoped post body",
            &client.pubkey,
            Some(&key),
            &mut scoped,
        )
        .expect("scoped post encodes");

        assert_eq!(
            ack_unscoped, ack_scoped,
            "the ACK hash is over the plaintext"
        );
        assert_eq!(n_scoped, n_unscoped + 4);
        let payload = &unscoped[2..n_unscoped];
        assert_eq!(
            scoped[0],
            Header::new(RouteType::TransportFlood, PayloadType::TxtMsg).0
        );
        assert_eq!(
            &scoped[1..5],
            &protocol::region::scoped_transport_codes(&key, PayloadType::TxtMsg as u8, payload)
        );
        assert_eq!(scoped[5], PathLen::new(2, 0).unwrap().0);
        assert_eq!(&scoped[6..n_scoped], payload, "DM envelope byte-identical");
    }

    // ── Login: decode both reply forms ──────────────────────────────────────

    #[test]
    fn decode_login_response_datagram_records_permission_no_out_path() {
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        let outcome = login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        assert_eq!(outcome.permissions, RoomPermission::ReadWrite);
        assert_eq!(
            outcome.out_path, None,
            "direct RESPONSE teaches no new path"
        );
    }

    #[test]
    fn decode_login_path_return_records_permission_and_learns_out_path() {
        // Build a synthetic PATH-return bundling a RESPONSE, mirroring
        // `protocol::room`'s own `decode_path_return_accepts_bundled_response_extra`
        // golden vector, but exercised through this module's login decoder —
        // the flood-login case that actually happens on first contact.
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);

        let mut response = [0u8; 13];
        response[4] = protocol::room::RESP_SERVER_LOGIN_OK;
        response[7] = RoomPermission::Admin as u8;

        let mut inner = [0u8; 32];
        inner[0] = 0x01; // path_len: 1-byte hashes (bits[7:6]=00), 1 hop (bits[5:0]=1)
        inner[1] = 0xAB; // the one learned hop
        inner[2] = 0x01; // extra_type = PAYLOAD_TYPE_RESPONSE
        inner[3..16].copy_from_slice(&response);

        let mut wire = [0u8; 256];
        let n = protocol::codec::encode_dm_payload(
            &shared,
            client.pub_hash(),
            server.pub_hash(),
            &inner[..16],
            &mut wire,
        );

        let outcome = decode_login_path_return(&shared, &wire[..n]).unwrap();
        assert_eq!(outcome.permissions, RoomPermission::Admin);
        let (path, len) = outcome.out_path.expect("PATH-return must teach a route");
        assert_eq!(len, 1);
        assert_eq!(path[0], 0xAB);
    }

    /// **The HIL defect of `meshcadet-room-notify-suppression-full-
    /// enumeration-fix`, at its source.** A room server that is this
    /// device's direct radio neighbour returns a PATH with ZERO hops — a
    /// fully legal `path_len` byte (`protocol::codec::
    /// decode_path_return_plaintext`'s `hop_count` is simply `0`) and a
    /// fully usable route-direct target. It lands in `out_path_len` as `0`,
    /// which used to be indistinguishable from "no route learned yet": the
    /// scheduler re-flooded the login forever, never sent a keep-alive, and
    /// so the drain window's only closer never ran and every inbound post
    /// was silently absorbed.
    #[test]
    fn zero_hop_path_return_is_a_learned_route_not_an_unlearned_one() {
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);

        let mut response = [0u8; 13];
        response[4] = protocol::room::RESP_SERVER_LOGIN_OK;
        response[7] = RoomPermission::ReadWrite as u8;

        let mut inner = [0u8; 32];
        inner[0] = 0x00; // path_len: 1-byte hashes, ZERO hops — direct neighbour
        inner[1] = 0x01; // extra_type = PAYLOAD_TYPE_RESPONSE
        inner[2..15].copy_from_slice(&response);

        let mut wire = [0u8; 256];
        let n = protocol::codec::encode_dm_payload(
            &shared,
            client.pub_hash(),
            server.pub_hash(),
            &inner[..15],
            &mut wire,
        );

        let outcome = decode_login_path_return(&shared, &wire[..n]).unwrap();
        let (_, len) = outcome
            .out_path
            .expect("a zero-hop PATH-return still TEACHES a route");
        assert_eq!(len, 0, "zero hops is the whole point of this case");

        let mut session = PersistedRoomSession::EMPTY;
        assert!(!session.has_route(), "nothing learned before the login");
        session.apply_login_outcome(&outcome);

        assert!(
            session.has_route(),
            "a zero-hop reply taught a route: the scheduler must take the keep-alive branch, \
             not re-flood the login forever"
        );
        assert_eq!(
            session.out_path_len, 0,
            "and the hop count really is 0 — which is exactly why it cannot double as the \
             'no route' sentinel"
        );

        // The consequence that actually matters: a keep-alive — the drain
        // window's only normal closer — can now be built for this session.
        let mut frame = [0u8; MAX_KEEP_ALIVE_FRAME_LEN];
        assert!(
            encode_room_keep_alive_frame(
                &shared,
                server.pub_hash(),
                client.pub_hash(),
                &session.out_path[..session.out_path_len as usize],
                5_000,
                0,
                &mut frame,
            )
            .is_some(),
            "the closer must be reachable for a direct-neighbour room server"
        );
    }

    /// The other half of the same invariant: invalidating a route must clear
    /// BOTH halves. On a zero-hop route the hop bytes are already empty, so
    /// zeroing them alone would leave `has_route()` stuck true and the
    /// re-flood branch permanently unreachable — a route that can never be
    /// relearned is the mirror image of one that can never be recognised.
    #[test]
    fn keep_alive_stall_invalidation_clears_a_zero_hop_route_too() {
        let mut session = PersistedRoomSession::EMPTY;
        session.apply_login_outcome(&RoomLoginOutcome {
            permissions: RoomPermission::ReadWrite,
            out_path: Some(([0u8; MAX_PATH_SIZE], 0)),
            server_ts: 0,
        });
        assert!(session.has_route());

        let mut stall = RoomKeepAliveStall::new();
        assert!(!stall.on_tick(true, &mut session), "one miss is tolerated");
        assert!(
            session.has_route(),
            "one miss must not invalidate the route"
        );
        assert!(
            stall.on_tick(true, &mut session),
            "the second consecutive miss invalidates"
        );
        assert!(
            !session.has_route(),
            "invalidation must make the re-flood branch reachable again"
        );
    }

    /// The regression this mission fixes: a still-outstanding prior ack
    /// must NOT be overwritten by a fresh keep-alive send while the miss
    /// streak is still within `RoomKeepAliveStall`'s tolerance — see
    /// `keep_alive_tick_should_send`'s doc for the mechanism.
    #[test]
    fn keep_alive_tick_should_send_waits_while_prior_ack_outstanding() {
        assert!(
            !keep_alive_tick_should_send(true),
            "a still-outstanding prior ack must block a new send this tick"
        );
    }

    /// The routine case: nothing outstanding (either none sent yet, or the
    /// prior keep-alive was ACKed in time) — the scheduler is free to send.
    #[test]
    fn keep_alive_tick_should_send_proceeds_when_nothing_outstanding() {
        assert!(
            keep_alive_tick_should_send(false),
            "with no ack outstanding the scheduler must be free to send"
        );
    }

    /// `route_known` is RAM-only by design — the on-flash blob format is
    /// unchanged, so a resumed session can only claim a route it can prove
    /// by hop count. A zero-hop route is therefore forgotten across a
    /// reboot and relearned from the boot login's reply seconds later. This
    /// pins the deliberate asymmetry so nobody "fixes" it into a blob-length
    /// change that collides with the retired guard-era trust byte.
    #[test]
    fn a_zero_hop_route_is_not_persisted_and_resumes_as_unlearned() {
        let mut session = PersistedRoomSession::EMPTY;
        session.apply_login_outcome(&RoomLoginOutcome {
            permissions: RoomPermission::ReadWrite,
            out_path: Some(([0u8; MAX_PATH_SIZE], 0)),
            server_ts: 0,
        });
        assert!(session.has_route());

        let mut blob = [0u8; PERSISTED_ROOM_SESSION_LEN];
        let n = encode_persisted_room_session(&session, &mut blob);
        assert_eq!(n, PRE_SYNC_GUARD_LEN, "blob format must be unchanged");

        let resumed = decode_persisted_room_session(&blob[..n]).unwrap();
        assert!(
            !resumed.has_route(),
            "a resumed zero-hop session re-floods ONE login and relearns — cheaper than a \
             blob-length migration that is ambiguous with the guard-era trust byte"
        );
    }

    #[test]
    fn decode_login_path_return_rejects_bundled_ack_as_not_a_login_reply() {
        // An ordinary bundled-ACK PATH-return (the pre-existing DM-ack case)
        // must not be mistaken for a login reply.
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);

        let mut inner = [0u8; 16];
        inner[0] = 0x40; // 0 hops
        inner[1] = 0x03; // extra_type = ACK
        inner[2..6].copy_from_slice(&[1, 2, 3, 4]);

        let mut wire = [0u8; 256];
        let n = protocol::codec::encode_dm_payload(
            &shared,
            client.pub_hash(),
            server.pub_hash(),
            &inner[..6],
            &mut wire,
        );

        assert_eq!(
            decode_login_path_return(&shared, &wire[..n]),
            Err(RoomSessionError::NotLoginReply)
        );
    }

    #[test]
    fn granted_permission_is_read_from_response_not_assumed_from_password() {
        // Non-negotiable acceptance bullet: a wrong password on an
        // allow_read_only server must decode as Guest, never ReadWrite —
        // the exact confusion `RoomPermission`'s type exists to prevent.
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", true);
        let outcome = login_direct(&mut double, &client, &server, b"totally-wrong", 1000);
        assert_eq!(outcome.permissions, RoomPermission::Guest);
    }

    #[test]
    fn apply_login_outcome_persists_permission_and_conditionally_out_path() {
        let mut extra = RoomExtra::EMPTY;
        extra.out_path[0] = 0xCC;
        extra.out_path_len = 1;

        // A direct-datagram outcome (no new path) must not blank an
        // already-learned out_path.
        apply_login_outcome(
            &mut extra,
            &RoomLoginOutcome {
                permissions: RoomPermission::ReadWrite,
                out_path: None,
                server_ts: 0,
            },
        );
        assert_eq!(extra.permissions, RoomPermission::ReadWrite as u8);
        assert_eq!(
            extra.out_path_len, 1,
            "existing out_path must survive a no-path reply"
        );
        assert_eq!(extra.out_path[0], 0xCC);

        // A flood PATH-return outcome overwrites it with the newly learned path.
        let mut new_path = [0u8; MAX_PATH_SIZE];
        new_path[0] = 0xEE;
        new_path[1] = 0xFF;
        apply_login_outcome(
            &mut extra,
            &RoomLoginOutcome {
                permissions: RoomPermission::Guest,
                out_path: Some((new_path, 2)),
                server_ts: 0,
            },
        );
        assert_eq!(extra.permissions, RoomPermission::Guest as u8);
        assert_eq!(extra.out_path_len, 2);
        assert_eq!(&extra.out_path[..2], &[0xEE, 0xFF]);
    }

    // ── Full session: login → 3 pushes → 3 ACKs → 3 history entries ────────

    #[test]
    fn full_session_three_pushes_three_acks_three_history_entries_in_order_no_dup() {
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0x13u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);

        let outcome = login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        assert_eq!(outcome.permissions, RoomPermission::ReadWrite);

        double.seed_post(&other_author.pubkey, 1001, b"post one");
        double.seed_post(&other_author.pubkey, 1002, b"post two");
        double.seed_post(&other_author.pubkey, 1003, b"post three");

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();
        let mut history: Vec<HistoryEntry> = Vec::new();
        let expected: [&[u8]; 3] = [b"post one", b"post two", b"post three"];

        for expected_text in expected {
            let mut wire = [0u8; 256];
            let n = double
                .push_next(&client.pubkey, &mut wire)
                .expect("an eligible post must be pushed");

            let outcome =
                handle_room_push(&shared, &wire[..n], &client.pubkey, conv_hash, &history)
                    .expect("push must decode");
            let entry = outcome.entry.expect("a fresh push must produce an entry");
            assert_eq!(&entry.text[..entry.text_len as usize], expected_text);
            history.push(entry);

            assert!(
                double.handle_ack(&client.pubkey, &outcome.ack_hash),
                "our computed ack_hash must match the double's pending push"
            );
        }

        assert_eq!(
            history.len(),
            3,
            "no duplicates: exactly one entry per post"
        );
        assert_eq!(
            history.iter().map(|e| e.timestamp).collect::<Vec<_>>(),
            vec![1001, 1002, 1003],
            "entries appended in delivery order"
        );
        // The double's own sync is fully drained: no 4th push.
        let mut wire = [0u8; 256];
        assert!(double.push_next(&client.pubkey, &mut wire).is_none());
    }

    // ── ACK is non-negotiable: suppressing it stalls the double's sync ─────

    #[test]
    fn suppressing_the_ack_stalls_the_sync() {
        // Regression guard for the campaign's non-negotiable ACK invariant:
        // if the caller decodes a push via `handle_room_push` but never feeds
        // `ack_hash` back to the server (the exact bug "forget to transmit
        // the ACK" would cause), the double's drip must never advance to the
        // next post. This test fails if a future change removes the ACK step
        // from the exercised call sequence below.
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0x14u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);

        double.seed_post(&other_author.pubkey, 2001, b"first");
        double.seed_post(&other_author.pubkey, 2002, b"second");

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();

        let mut wire1 = [0u8; 256];
        let n1 = double
            .push_next(&client.pubkey, &mut wire1)
            .expect("first push must succeed");
        let outcome1 = handle_room_push(&shared, &wire1[..n1], &client.pubkey, conv_hash, &[])
            .expect("first push must decode");
        assert!(outcome1.entry.is_some());

        // Do NOT call double.handle_ack here — simulates a client that
        // decoded the push but failed to transmit its ACK.
        let mut wire2 = [0u8; 256];
        assert!(
            double.push_next(&client.pubkey, &mut wire2).is_none(),
            "sync must stall: no ACK was ever sent for the first push"
        );

        // Now actually send the ACK our outcome computed: the stall clears.
        assert!(double.handle_ack(&client.pubkey, &outcome1.ack_hash));
        let mut wire3 = [0u8; 256];
        assert!(
            double.push_next(&client.pubkey, &mut wire3).is_some(),
            "sending the withheld ACK must unstall the next push"
        );
    }

    // ── Dedup against existing history: a replayed push is not re-appended ──

    #[test]
    fn replayed_push_still_acks_but_is_not_re_appended() {
        // A room server retries an unacked push with a bumped `attempt`
        // counter (MyMesh.cpp's retry path) — a different frame on the wire,
        // same logical post. `handle_room_push` must recognise the content
        // duplicate against `recent_history` and skip the second append,
        // while still returning an ack_hash (the ACK is not conditioned on
        // dedup — see this module's doc).
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();

        // Simulate the server's first attempt (attempt=0) and a retry
        // (attempt=1) of the identical logical post — built directly (not via
        // the double, which doesn't model retries) since only the content
        // dedup behavior is under test here.
        let mut plaintext = [0u8; 32];
        let post_ts: u32 = 5000;
        let author_prefix = [0x01, 0x02, 0x03, 0x04];
        let text = b"hello room";
        plaintext[0..4].copy_from_slice(&post_ts.to_le_bytes());
        plaintext[5..9].copy_from_slice(&author_prefix);
        plaintext[9..9 + text.len()].copy_from_slice(text);

        let mut wire_attempt0 = [0u8; 256];
        plaintext[4] = protocol::room::TXT_TYPE_SIGNED_PLAIN << 2; // attempt=0
        let n0 = protocol::codec::encode_dm_payload(
            &shared,
            client.pub_hash(),
            server.pub_hash(),
            &plaintext[..9 + text.len()],
            &mut wire_attempt0,
        );

        let mut wire_attempt1 = [0u8; 256];
        plaintext[4] = (protocol::room::TXT_TYPE_SIGNED_PLAIN << 2) | 1; // attempt=1 (retry)
        let n1 = protocol::codec::encode_dm_payload(
            &shared,
            client.pub_hash(),
            server.pub_hash(),
            &plaintext[..9 + text.len()],
            &mut wire_attempt1,
        );
        assert_ne!(
            &wire_attempt0[..n0],
            &wire_attempt1[..n1],
            "a bumped attempt counter must change the frame bytes"
        );

        let mut history: Vec<HistoryEntry> = Vec::new();
        let first = handle_room_push(
            &shared,
            &wire_attempt0[..n0],
            &client.pubkey,
            conv_hash,
            &history,
        )
        .unwrap();
        history.push(first.entry.expect("first delivery must produce an entry"));

        let retry = handle_room_push(
            &shared,
            &wire_attempt1[..n1],
            &client.pubkey,
            conv_hash,
            &history,
        )
        .unwrap();
        assert!(
            retry.entry.is_none(),
            "a content-identical retry must not produce a second history entry"
        );
        // The retry's ack_hash legitimately differs from the first attempt's —
        // `room_push_ack_hash` folds the `attempt` counter into the hashed
        // type byte (`MyMesh.cpp:71`), so each retransmit attempt has its own
        // ack_hash the server recomputes to match. The ACK is still
        // unconditional either way: this test's point is that dedup gates
        // the HISTORY APPEND only, never the ACK itself.
        assert_ne!(retry.ack_hash, [0u8; 4]);
    }

    #[test]
    fn author_pubkey_prefix_round_trips_through_the_outcome() {
        // A room push carries no sender NAME on the wire — only the first 4
        // bytes of the original poster's pubkey (`RoomPushOutcome::
        // author_pubkey_prefix`'s doc). The caller (`firmware/src/main.rs`,
        // which owns the contact list) resolves this against its contacts to
        // build the sender-parity "<name>: " prefix; this decode step must
        // hand back the ORIGINAL poster's prefix, not the room server's own.
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0x42u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        double.seed_post(&other_author.pubkey, 2000, b"hi");

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();
        let mut wire = [0u8; 256];
        let n = double
            .push_next(&client.pubkey, &mut wire)
            .expect("an eligible post must be pushed");
        let outcome = handle_room_push(&shared, &wire[..n], &client.pubkey, conv_hash, &[])
            .expect("push must decode");

        assert_eq!(
            &outcome.author_pubkey_prefix,
            &other_author.pubkey[0..4],
            "author_pubkey_prefix must be the ORIGINAL poster's, not the room server's"
        );
    }

    #[test]
    fn dedup_survives_a_reboot_reseed_from_sender_prefixed_history() {
        // Regression guard for the reboot dedup break this mission's
        // sender-render fix would otherwise introduce: the caller
        // (`firmware/src/main.rs::handle_room_push_frame`) formats a
        // "<name>: " sender prefix onto the body before persisting it (see
        // `RoomPushOutcome::author_pubkey_prefix`'s doc), and `RoomRuntime::
        // recent` — the `recent_history` this dedup check runs against — is
        // reseeded at boot straight from that SAME persisted, now-prefixed
        // store. A same-session dedup check always compares raw wire text
        // against raw (never-prefixed) `recent` entries; a post-reboot one
        // compares raw wire text against prefixed entries. Both must
        // recognise a room-server retry of an already-known post as a
        // duplicate — `is_duplicate_post` must strip a stored prefix before
        // comparing, not assume `recent` is always unprefixed.
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0x99u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        double.seed_post(&other_author.pubkey, 3000, b"still here");

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();
        let mut wire = [0u8; 256];
        let n = double
            .push_next(&client.pubkey, &mut wire)
            .expect("an eligible post must be pushed");

        // Simulate the caller's post-format, post-persist, post-reboot-reseed
        // shape: `recent` holds the SAME post but with a sender prefix baked
        // into `text` (exactly what `append_history` would have stored, and
        // what a reboot's history-hydrate copies verbatim into
        // `RoomRuntime::recent` — see `main.rs`'s hydrate loop).
        let mut prefixed = HistoryEntry {
            sender_hash: conv_hash,
            msg_type: HistoryMsgType::Dm,
            timestamp: 3000,
            text: [0; MAX_HISTORY_TEXT_LEN],
            text_len: 0,
        };
        let prefixed_text = b"Someone: still here";
        prefixed.text[..prefixed_text.len()].copy_from_slice(prefixed_text);
        prefixed.text_len = prefixed_text.len() as u8;
        let recent = vec![prefixed];

        let outcome = handle_room_push(&shared, &wire[..n], &client.pubkey, conv_hash, &recent)
            .expect("push must decode");
        assert!(
            outcome.entry.is_none(),
            "a post already known (under a sender-prefixed stored form) must dedup, not re-append"
        );
    }

    /// A room post long enough to exceed the 64-byte history budget must be
    /// clamped on a UTF-8 boundary: the persisted slot is reloaded with
    /// `from_utf8_lossy`, so a byte cut inside a multi-byte codepoint would
    /// paint U+FFFD (not in the bundled font — a blank cell).
    #[test]
    fn room_history_entry_truncates_on_a_utf8_boundary() {
        // 63 ASCII + one 3-byte `€` = 66 bytes: the 64-byte cap lands inside
        // the `€`, which must be dropped whole rather than stored as 2 bytes.
        let text = format!("{}€", "a".repeat(63));
        let entry = build_history_entry(0x42, 1234, text.as_bytes());
        let stored = &entry.text[..entry.text_len as usize];
        assert_eq!(stored, "a".repeat(63).as_bytes());
        assert!(core::str::from_utf8(stored).is_ok());

        // 16 × 😀 = 64 bytes exactly: fits, and nothing is dropped.
        let text = "😀".repeat(16);
        let entry = build_history_entry(0x42, 1234, text.as_bytes());
        let stored = &entry.text[..entry.text_len as usize];
        assert_eq!(stored, text.as_bytes());
        assert!(!String::from_utf8_lossy(stored).contains('\u{FFFD}'));
    }

    // ── Permission byte is read from the response, never assumed ───────────

    #[test]
    fn guest_permission_from_wrong_password_is_not_confused_with_read_write() {
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", true);
        let outcome = login_direct(
            &mut double,
            &client,
            &server,
            b"not-the-guest-password",
            1000,
        );
        assert_eq!(
            outcome.permissions,
            RoomPermission::Guest,
            "wrong password on an allow_read_only server must decode as Guest, not ReadWrite"
        );

        let mut extra = RoomExtra::EMPTY;
        apply_login_outcome(&mut extra, &outcome);
        assert_eq!(
            extra.permission(),
            RoomPermission::Guest,
            "the stored RoomExtra must reflect exactly what the server granted"
        );
    }

    // ── A ReadWrite login round-trips a post through the double, unaffected ──

    #[test]
    fn read_write_permission_can_post_through_the_double() {
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        let outcome = login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        assert_eq!(outcome.permissions, RoomPermission::ReadWrite);
        assert!(outcome.permissions.can_post());

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut post_wire = [0u8; 256];
        let n = encode_room_post(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            2000,
            0,
            b"it works",
            &mut post_wire,
        );
        let ack = double.handle_post(&client.pubkey, &post_wire[..n]).unwrap();
        assert_eq!(
            ack,
            room_post_ack_hash(2000, 0, b"it works", &client.pubkey)
        );
    }

    // ── decode_dm_payload sanity: RESPONSE datagram error path ──────────────

    #[test]
    fn decode_login_response_datagram_wrong_secret_fails_mac() {
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut anon_req = [0u8; 128];
        let n = encode_anon_req_login(
            &shared,
            server.pub_hash(),
            &client.pubkey,
            1000,
            0,
            b"guest-pw",
            &mut anon_req,
        );
        let mut reply_wire = [0u8; 64];
        let reply_len = double
            .handle_login(&anon_req[..n], &mut reply_wire)
            .unwrap();

        let wrong_secret = [0xEEu8; 32];
        assert_eq!(
            decode_login_response_datagram(&wrong_secret, &reply_wire[..reply_len]),
            Err(RoomSessionError::Codec(CodecError::MacMismatch))
        );
    }

    // ── PersistedRoomSession: standalone codec round trip ───────────────────

    #[test]
    fn persisted_room_session_round_trips_through_encode_decode() {
        let mut out_path = [0u8; MAX_PATH_SIZE];
        out_path[0] = 0x11;
        out_path[1] = 0x22;
        let state = PersistedRoomSession {
            permissions: RoomPermission::ReadWrite as u8,
            sync_since: 0xDEAD_BEEF,
            out_path,
            out_path_len: 2,
            last_room_ts: 1_800_000_000, // plausible wall-clock reading
            route_known: true,
        };

        let mut blob = [0u8; PERSISTED_ROOM_SESSION_LEN];
        let n = encode_persisted_room_session(&state, &mut blob);
        assert_eq!(n, PRE_SYNC_GUARD_LEN);

        let decoded = decode_persisted_room_session(&blob[..n]).unwrap();
        assert_eq!(decoded, state);
    }

    #[test]
    fn persisted_room_session_decode_rejects_truncated_blob() {
        let short = [0u8; PRE_SYNC_GUARD_LEN - 1];
        assert_eq!(decode_persisted_room_session(&short), None);
    }

    #[test]
    fn persisted_room_session_decode_accepts_a_guard_era_blob_ignoring_trailing_byte() {
        // Backward compatibility: a device that already ran the (now
        // retired) pre-sync-poisoning guard may still have a
        // `PERSISTED_ROOM_SESSION_LEN`-byte blob on flash — one byte longer
        // than what this crate writes today. Decoding one must still
        // succeed and must simply ignore that trailing byte — there is no
        // field left to populate from it.
        let mut out_path = [0u8; MAX_PATH_SIZE];
        out_path[0] = 0xAB;
        let state = PersistedRoomSession {
            permissions: RoomPermission::Guest as u8,
            sync_since: 42,
            out_path,
            out_path_len: 1,
            last_room_ts: 1_700_000_000,
            route_known: true,
        };
        let mut blob = [0u8; PERSISTED_ROOM_SESSION_LEN];
        encode_persisted_room_session(&state, &mut blob); // writes PRE_SYNC_GUARD_LEN bytes
        blob[PRE_SYNC_GUARD_LEN] = 1; // simulate a guard-era firmware's trailing trust byte

        let decoded = decode_persisted_room_session(&blob[..PERSISTED_ROOM_SESSION_LEN])
            .expect("a guard-era-length blob must still decode");
        assert_eq!(decoded, state);
    }

    #[test]
    fn persisted_room_session_decode_leaves_a_poisoned_last_room_ts_untouched() {
        // Finding F (`meshcadet-room-clock-plausibility-bounds`): decoding a
        // legacy blob with an implausibly far-future `last_room_ts` (e.g. a
        // pre-`meshcadet-room-monotonic-tx-timestamp` firmware's
        // `esp_random()`-seeded boot login) must leave it exactly as
        // persisted, NOT reset it to `0`. An earlier revision of this
        // function did reset it — that "repair" only ever touched this
        // device's own watermark, never the room server's mirrored
        // `client->last_timestamp`, so a device that was actually posting
        // fine at this poisoned watermark would have its client-side value
        // dropped BELOW what the server already recorded, permanently
        // stalling every future send. Leaving the value alone keeps whatever
        // relationship already exists with the server intact.
        let mut out_path = [0u8; MAX_PATH_SIZE];
        out_path[0] = 0xCD;
        let poisoned = PersistedRoomSession {
            permissions: RoomPermission::ReadWrite as u8,
            sync_since: 7,
            out_path,
            out_path_len: 1,
            last_room_ts: 0xFFFF_0000, // ~year 2554: absurdly far in the future
            route_known: true,
        };
        let mut blob = [0u8; PERSISTED_ROOM_SESSION_LEN];
        let n = encode_persisted_room_session(&poisoned, &mut blob);

        let decoded = decode_persisted_room_session(&blob[..n]).unwrap();
        assert_eq!(
            decoded, poisoned,
            "decode must round-trip a poisoned last_room_ts unchanged, not repair it"
        );
    }

    #[test]
    fn persisted_room_session_decode_leaves_a_plausible_last_room_ts_alone() {
        // A genuine, merely large-looking wall-clock reading well within
        // this device's service life must obviously round-trip untouched
        // too — decode no longer distinguishes it from the poisoned case
        // above (Finding F: there is no load-time ceiling check left at
        // all), but the case is worth pinning in its own right.
        let state = PersistedRoomSession {
            permissions: RoomPermission::ReadWrite as u8,
            sync_since: 0,
            out_path: [0u8; MAX_PATH_SIZE],
            out_path_len: 0,
            last_room_ts: ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS - 1,
            route_known: false,
        };
        let mut blob = [0u8; PERSISTED_ROOM_SESSION_LEN];
        let n = encode_persisted_room_session(&state, &mut blob);
        let decoded = decode_persisted_room_session(&blob[..n]).unwrap();
        assert_eq!(
            decoded.last_room_ts,
            ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS - 1
        );
    }

    #[test]
    fn persisted_room_session_from_room_extra_snapshots_the_provisioning_seed() {
        let mut extra = RoomExtra::EMPTY;
        extra.permissions = RoomPermission::Guest as u8;
        extra.sync_since = 7;

        let state = PersistedRoomSession::from_room_extra(&extra);
        assert_eq!(state.permission(), RoomPermission::Guest);
        assert_eq!(state.sync_since, 7);
    }

    #[test]
    fn persisted_room_session_apply_login_outcome_matches_room_extra_variant() {
        let outcome = RoomLoginOutcome {
            permissions: RoomPermission::Admin,
            out_path: Some(([0xAAu8; MAX_PATH_SIZE], 3)),
            server_ts: 0,
        };

        let mut extra = RoomExtra::EMPTY;
        apply_login_outcome(&mut extra, &outcome);

        let mut state = PersistedRoomSession::EMPTY;
        state.apply_login_outcome(&outcome);

        assert_eq!(state.permissions, extra.permissions);
        assert_eq!(state.out_path_len, extra.out_path_len);
        assert_eq!(
            &state.out_path[..state.out_path_len as usize],
            &extra.out_path[..extra.out_path_len as usize]
        );
    }

    #[test]
    fn record_sent_timestamp_never_regresses() {
        // The plain, ordinary monotonic behavior `RoomPostError::
        // NonMonotonicTimestamp` relies on: a smaller `ts` never rewinds
        // the high-water mark.
        let mut state = PersistedRoomSession::EMPTY;
        state.record_sent_timestamp(100);
        assert_eq!(state.last_room_ts, 100);
        state.record_sent_timestamp(50); // smaller: ignored
        assert_eq!(state.last_room_ts, 100);
        state.record_sent_timestamp(101);
        assert_eq!(state.last_room_ts, 101);
    }

    // ── Room TX timestamp (`meshcadet-room-monotonic-tx-timestamp`) ────────

    #[test]
    fn room_tx_timestamp_never_exceeds_wall_clock_while_untrusted() {
        // Acceptance: no room frame carries a value above real wall clock
        // while the clock is untrusted. Simulate many successive unsynced
        // sends (boot logins/reflood attempts/keep-alives across many
        // reboots, GPS never fixing) — each one only ever bumps the floor
        // by 1, so even after many sends the value stays nowhere near a
        // real wall-clock reading.
        const PLAUSIBLE_REAL_NOW_SECS: u32 = 1_800_000_000;
        let mut state = PersistedRoomSession::EMPTY;
        for _ in 0..1000 {
            let ts = room_tx_timestamp(None, state.last_room_ts);
            assert!(
                ts < PLAUSIBLE_REAL_NOW_SECS,
                "an untrusted room TX timestamp must never approach real wall-clock time"
            );
            state.record_sent_timestamp(ts);
        }
        assert_eq!(state.last_room_ts, 1000);
    }

    #[test]
    fn room_tx_timestamp_strictly_increases_across_a_simulated_reboot() {
        // Acceptance: the value strictly increases across a simulated
        // reboot (persist -> reload -> next send is strictly greater) —
        // the whole point of seeding from persistence instead of a fresh
        // `esp_random()` draw every boot.
        let mut state = PersistedRoomSession::EMPTY;
        let boot1_ts = room_tx_timestamp(None, state.last_room_ts);
        state.record_sent_timestamp(boot1_ts);

        let mut blob = [0u8; PERSISTED_ROOM_SESSION_LEN];
        let n = encode_persisted_room_session(&state, &mut blob);
        let reloaded = decode_persisted_room_session(&blob[..n]).unwrap();

        // "Reboot": still no GPS fix yet.
        let boot2_ts = room_tx_timestamp(None, reloaded.last_room_ts);
        assert!(
            boot2_ts > boot1_ts,
            "a reboot must never regress or repeat the room TX timestamp"
        );
    }

    #[test]
    fn room_tx_timestamp_rebases_upward_on_sync_with_no_regression() {
        // Acceptance: a GPS sync rebases the value upward with no
        // regression.
        let mut state = PersistedRoomSession::EMPTY;
        for _ in 0..3 {
            let ts = room_tx_timestamp(None, state.last_room_ts);
            state.record_sent_timestamp(ts);
        }
        assert_eq!(state.last_room_ts, 3);

        // GPS syncs: a real wall-clock reading, far above the small
        // unsynced watermark, takes over.
        let synced_ts = room_tx_timestamp(Some(1_800_000_000), state.last_room_ts);
        assert_eq!(synced_ts, 1_800_000_000);
        state.record_sent_timestamp(synced_ts);
        assert_eq!(state.last_room_ts, 1_800_000_000);

        // A later sync dropout must not regress back toward the small
        // pre-sync values — the floor is now the synced watermark.
        let dropout_ts = room_tx_timestamp(None, state.last_room_ts);
        assert_eq!(dropout_ts, 1_800_000_001);
    }

    // ── Clock provenance (`meshcadet-room-adopt-server-time`) ──────────────

    #[test]
    fn login_server_ts_establishes_a_trusted_clock_with_no_gps() {
        // Acceptance: a login reply carrying a server timestamp establishes
        // a trusted wall clock on a device with no GPS sync.
        let now_ms = 60_000;
        let clock = adopt_server_clock(None, /* gps_verified */ false, now_ms, 1_800_000_000);
        let (secs, source) = trusted_wall_clock_secs(None, false, clock, now_ms);
        assert_eq!(secs, Some(1_800_000_000));
        assert_eq!(source, ClockSource::RoomServer);
    }

    /// Acceptance (`meshcadet-room-clock-ux`): `AdoptedServerClock::age_secs`
    /// ticks forward with elapsed uptime, mirroring `now_secs`'s own
    /// anchor-plus-elapsed shape — the GPS status screen's relative-age line
    /// for a room-server-sourced clock.
    #[test]
    fn adopted_server_clock_age_secs_ticks_forward_with_elapsed_uptime() {
        let anchor_ms = 60_000;
        let clock = adopt_server_clock(None, false, anchor_ms, 1_800_000_000)
            .expect("first adoption must succeed");
        assert_eq!(clock.age_secs(anchor_ms), 0, "no time has elapsed yet");
        assert_eq!(clock.age_secs(anchor_ms + 5_000), 5, "5s elapsed");
        assert_eq!(
            clock.age_secs(anchor_ms.saturating_sub(1_000)),
            0,
            "before the anchor saturates to 0, never underflows"
        );
    }

    #[test]
    fn verified_gps_outranks_server_time_and_adoption_never_regresses() {
        // Acceptance: a VERIFIED GPS sync outranks server time (adopting
        // server time never overrides a verified-GPS-synced clock, and
        // never moves a trusted clock backwards).
        let now_ms = 0;

        // Verified GPS is synced right now: a server_ts reply must not
        // displace it — `adopt_server_clock` leaves `current` untouched,
        // and even if a stale adopted clock were passed in,
        // `trusted_wall_clock_secs` reports GPS's own reading, not the
        // server's.
        let unchanged =
            adopt_server_clock(None, /* gps_verified */ true, now_ms, 1_900_000_000);
        assert_eq!(
            unchanged, None,
            "verified GPS must not adopt a server clock"
        );
        let (secs, source) = trusted_wall_clock_secs(
            Some(1_800_000_000),
            /* gps_verified */ true,
            unchanged,
            now_ms,
        );
        assert_eq!(secs, Some(1_800_000_000), "GPS's own reading wins");
        assert_eq!(source, ClockSource::Gps);

        // No GPS: a first server_ts is adopted...
        let clock = adopt_server_clock(None, false, now_ms, 1_800_000_000);
        assert!(clock.is_some());
        // ...but a LATER, LOWER reading (a stale reply, a reordered login
        // retry) must never drag the adopted clock backwards.
        let later_ms = 10_000; // 10s elapsed => existing anchor now reports 1_800_000_010
        let regressed = adopt_server_clock(clock, false, later_ms, 1_700_000_000);
        let (secs, source) = trusted_wall_clock_secs(None, false, regressed, later_ms);
        assert_eq!(
            secs,
            Some(1_800_000_010),
            "a lower server_ts must not regress the adopted clock"
        );
        assert_eq!(source, ClockSource::RoomServer);

        // A genuine advance (a later login/push, further in real time) is
        // adopted, moving the clock forward.
        let advanced = adopt_server_clock(regressed, false, later_ms, 1_800_000_500);
        let (secs, _) = trusted_wall_clock_secs(None, false, advanced, later_ms);
        assert_eq!(secs, Some(1_800_000_500));
    }

    // ── Unverified GPS vs. room server (`meshcadet-clock-source-provenance-
    // and-sync-age`): the decided room-server-vs-drifted-GNSS-RTC policy ──

    #[test]
    fn unverified_gps_does_not_block_room_server_adoption() {
        // Acceptance: unlike a VERIFIED GPS sync, an UNVERIFIED (RTC-
        // derived) GPS sync must not block `adopt_server_clock` from
        // adopting a room server's own clock — only a real fix does.
        let now_ms = 0;
        let adopted =
            adopt_server_clock(None, /* gps_verified */ false, now_ms, 1_800_000_000);
        assert!(
            adopted.is_some(),
            "an unverified GPS sync must not block room-server adoption"
        );
    }

    #[test]
    fn room_server_outranks_unverified_gps_but_not_verified_gps() {
        // Acceptance: the three-tier priority order —
        // verified GPS > adopted room server > unverified GPS > none.
        let now_ms = 0;
        let server_clock = adopt_server_clock(None, false, now_ms, 1_800_000_000);
        assert!(server_clock.is_some());

        // Unverified GPS + an adopted room server: the room server wins —
        // it is externally-stamped and continuously refreshed, while the
        // unverified GPS sync is a one-shot boot-time RTC reading that can
        // drift or have been set from a stale prior fix.
        let (secs, source) = trusted_wall_clock_secs(
            Some(1_900_000_000),
            /* gps_verified */ false,
            server_clock,
            now_ms,
        );
        assert_eq!(
            secs,
            Some(1_800_000_000),
            "room server wins over unverified GPS"
        );
        assert_eq!(source, ClockSource::RoomServer);

        // Verified GPS still wins over an adopted room server.
        let (secs, source) = trusted_wall_clock_secs(
            Some(1_900_000_000),
            /* gps_verified */ true,
            server_clock,
            now_ms,
        );
        assert_eq!(
            secs,
            Some(1_900_000_000),
            "verified GPS still wins over room server"
        );
        assert_eq!(source, ClockSource::Gps);

        // Unverified GPS with NO adopted room server: still better than
        // nothing.
        let (secs, source) = trusted_wall_clock_secs(Some(1_900_000_000), false, None, now_ms);
        assert_eq!(secs, Some(1_900_000_000));
        assert_eq!(source, ClockSource::GpsUnverified);
    }

    // ── Clock plausibility bound (`meshcadet-room-clock-plausibility-bounds`,
    // Finding C) ─────────────────────────────────────────────────────────

    #[test]
    fn adopt_server_clock_refuses_a_far_future_server_ts() {
        // A server_ts at or beyond the plausibility ceiling must never be
        // adopted as the device-wide trusted clock — a single wrong-clock
        // (or hostile) room server must not be able to poison the ONE clock
        // every OTHER room's `record_sent_timestamp` ratchets off of.
        let now_ms = 0;
        let refused = adopt_server_clock(None, false, now_ms, ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS);
        assert_eq!(
            refused, None,
            "a far-future server_ts at the ceiling must not be adopted"
        );

        let refused = adopt_server_clock(None, false, now_ms, u32::MAX);
        assert_eq!(
            refused, None,
            "an even-more-implausible server_ts must not be adopted either"
        );

        // One tick below the ceiling is still plausible and must adopt.
        let adopted = adopt_server_clock(
            None,
            false,
            now_ms,
            ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS - 1,
        );
        assert!(
            adopted.is_some(),
            "a reading just below the ceiling is plausible and must adopt"
        );
    }

    #[test]
    fn adopt_server_clock_refuses_a_far_future_reading_without_disturbing_an_existing_clock() {
        // A device that already has a genuine adopted clock must not have it
        // clobbered by a later implausible reading (e.g. a second room
        // server's bad clock, or a corrupted push) — the existing, plausible
        // clock is preserved exactly as `current` unchanged, same as the
        // GPS-synced and stale-regression cases.
        let now_ms = 0;
        let clock = adopt_server_clock(None, false, now_ms, 1_800_000_000)
            .expect("a plausible first reading must adopt");

        let later_ms = 5_000;
        let still_the_same = adopt_server_clock(
            Some(clock),
            false,
            later_ms,
            ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS,
        );
        assert_eq!(
            still_the_same,
            Some(clock),
            "an implausible later reading must leave an already-adopted clock untouched"
        );
    }

    // ── `sync_since` vs. the server's own clock (Lead B,
    // `meshcadet-room-inbound-still-dead-after-two-fixes`) ─────────────────

    #[test]
    fn reconcile_sync_since_rewinds_the_exact_captured_gap() {
        // The actual values off the `b04e53b` HIL capture: a persisted
        // `sync_since` that survives reflash, ~808 days ahead of the SAME
        // login reply's `server_ts`. Before this fix, nothing ever compared
        // these two values — the drain starved forever.
        let sync_since = 1_785_586_431;
        let server_ts = 1_715_781_356;
        assert_eq!(
            reconcile_sync_since(sync_since, server_ts),
            Some(SYNC_SINCE_REWIND_FLOOR),
            "an 808-day-ahead sync_since must be rewound to the smallest legal \
             non-zero force_since, forcing a full resync"
        );
    }

    #[test]
    fn reconcile_sync_since_leaves_ordinary_lag_and_skew_alone() {
        // sync_since legitimately BEHIND the server's clock (the ordinary,
        // healthy case: there is a real backlog to drain) must never be
        // touched.
        assert_eq!(reconcile_sync_since(100, 100_000), None);

        // sync_since exactly equal to the server's clock, and a few minutes
        // ahead (ordinary propagation/processing skew) — both within
        // `SYNC_SINCE_SERVER_CLOCK_SLACK_SECS` — must also be left alone.
        assert_eq!(reconcile_sync_since(100_000, 100_000), None);
        assert_eq!(reconcile_sync_since(100_000 + 300, 100_000), None);
        assert_eq!(
            reconcile_sync_since(100_000 + SYNC_SINCE_SERVER_CLOCK_SLACK_SECS, 100_000),
            None,
            "exactly at the slack boundary must still be tolerated"
        );
    }

    #[test]
    fn reconcile_sync_since_trips_just_past_the_slack_boundary() {
        assert_eq!(
            reconcile_sync_since(100_000 + SYNC_SINCE_SERVER_CLOCK_SLACK_SECS + 1, 100_000),
            Some(SYNC_SINCE_REWIND_FLOOR),
            "one second past the slack boundary must rewind"
        );
    }

    #[test]
    fn reconcile_sync_since_ignores_an_unset_or_implausible_server_ts() {
        // `server_ts == 0` (no genuine reading yet) must never force a
        // rewind of an otherwise-legitimate sync_since.
        assert_eq!(reconcile_sync_since(1_785_586_431, 0), None);
        // An implausible (far-future) server_ts is exactly the case
        // `adopt_server_clock` already refuses to adopt — nothing
        // trustworthy to compare against here either.
        assert_eq!(
            reconcile_sync_since(1_785_586_431, ROOM_CLOCK_PLAUSIBILITY_CEILING_SECS),
            None
        );
    }

    #[test]
    fn reconcile_sync_since_is_idempotent_once_already_at_the_floor() {
        // A device that already rewound must not keep re-rewinding forever
        // (defensive — `sync_since` at the floor is never itself "ahead" of
        // a plausible server_ts in the first place, but this pins the
        // no-op explicitly).
        assert_eq!(reconcile_sync_since(SYNC_SINCE_REWIND_FLOOR, 0), None);
    }

    #[test]
    fn clock_provenance_reported_for_none_gps_and_room_server() {
        // Acceptance: clock provenance is reported correctly for each of
        // `None` / `Gps` / `RoomServer`.
        let now_ms = 0;

        let (secs, source) = trusted_wall_clock_secs(None, false, None, now_ms);
        assert_eq!(secs, None);
        assert_eq!(source, ClockSource::None);

        let (secs, source) = trusted_wall_clock_secs(Some(1_800_000_000), true, None, now_ms);
        assert_eq!(secs, Some(1_800_000_000));
        assert_eq!(source, ClockSource::Gps);

        let clock = adopt_server_clock(None, false, now_ms, 1_800_000_000);
        let (secs, source) = trusted_wall_clock_secs(None, false, clock, now_ms);
        assert_eq!(secs, Some(1_800_000_000));
        assert_eq!(source, ClockSource::RoomServer);
    }

    #[test]
    fn inbound_push_post_ts_raises_the_trusted_lower_bound() {
        // Acceptance: an inbound push's `post_ts` raises the trusted lower
        // bound — the same `adopt_server_clock` rule a login's `server_ts`
        // uses, since a push's `post_ts` is equally server-stamped
        // (`MyMesh.cpp:41-51`), just a weaker/continuous source rather than
        // a once-per-login one.
        let now_ms = 0;
        let clock = adopt_server_clock(None, false, now_ms, 1_800_000_000);

        // A later push, further in time, raises the bound.
        let after_push_ms = 5_000;
        let clock = adopt_server_clock(clock, false, after_push_ms, 1_800_000_100);
        let (secs, source) = trusted_wall_clock_secs(None, false, clock, after_push_ms);
        assert_eq!(secs, Some(1_800_000_100));
        assert_eq!(source, ClockSource::RoomServer);

        // A stale/reordered push must not lower it.
        let clock = adopt_server_clock(clock, false, after_push_ms, 1_000);
        let (secs, _) = trusted_wall_clock_secs(None, false, clock, after_push_ms);
        assert_eq!(
            secs,
            Some(1_800_000_100),
            "a stale push post_ts must not regress the adopted clock"
        );
    }

    #[test]
    fn login_server_ts_through_the_real_double_and_decode_path_is_adopted() {
        // End-to-end: unlike the tests above (which hand the pure
        // `adopt_server_clock`/`trusted_wall_clock_secs` combinator
        // constants directly), this one drives the FULL pipeline a real
        // device runs — `RoomServerDouble::handle_login` produces the wire
        // bytes, `decode_login_response_datagram` decodes them into a
        // `RoomLoginOutcome`, and only THEN is `outcome.server_ts` fed to
        // `adopt_server_clock` — proving the wire-decode-to-adoption path
        // works, not just the classifier in isolation.
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        double.set_server_time(1_800_000_000);

        let outcome = login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        assert_eq!(
            outcome.server_ts, 1_800_000_000,
            "the double's own clock, not the client's login timestamp"
        );

        let now_ms = 0;
        let clock = adopt_server_clock(
            None,
            /* gps_verified */ false,
            now_ms,
            outcome.server_ts,
        );
        let (secs, source) = trusted_wall_clock_secs(None, false, clock, now_ms);
        assert_eq!(secs, Some(1_800_000_000));
        assert_eq!(source, ClockSource::RoomServer);
    }

    /// Acceptance (`meshcadet-room-clock-ux`): a room post's LOCAL outbound-
    /// echo history entry must never be sourced from the wire nonce
    /// (`room_tx_timestamp`'s output) — only a genuine trusted wall-clock
    /// reading, or `TIMESTAMP_UNKNOWN` when there is none.
    #[test]
    fn room_post_history_timestamp_uses_the_trusted_clock_when_present() {
        assert_eq!(
            room_post_history_timestamp(Some(1_800_000_000)),
            1_800_000_000
        );
    }

    #[test]
    fn room_post_history_timestamp_is_unknown_sentinel_when_no_trusted_clock() {
        assert_eq!(
            room_post_history_timestamp(None),
            protocol::history::TIMESTAMP_UNKNOWN,
        );
    }

    /// REGRESSION: a GPS-denied device's own wire nonce
    /// (`room_tx_timestamp(None, last_room_ts)`, always `last_room_ts + 1`,
    /// e.g. `1` on a fresh session) must never leak through as a history
    /// timestamp — that nonce is exactly what an epoch-1970-adjacent value
    /// would be mistaken for if this helper were ever bypassed in favor of
    /// wiring `room_tx_timestamp`'s output straight into history.
    #[test]
    fn room_post_history_timestamp_never_equals_the_wire_nonce_when_unsynced() {
        let state = PersistedRoomSession::EMPTY;
        let wire_nonce = room_tx_timestamp(None, state.last_room_ts);
        let history_ts = room_post_history_timestamp(None);
        assert_ne!(history_ts, wire_nonce);
        assert_eq!(history_ts, protocol::history::TIMESTAMP_UNKNOWN);
    }

    #[test]
    fn a_post_succeeds_with_clock_synced_false_against_the_room_server_double() {
        // Acceptance: a post succeeds with `clock_synced == false` (against
        // the corrected `RoomServerDouble` — the post is stored and ACKed).
        // The refusal path stays for genuine non-monotonicity, but "clock
        // not yet synced" alone must never be a reason a post is refused
        // (Scope item 6).
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);

        // Unsynced boot login — never random, just the "nothing sent yet"
        // floor (`room_tx_timestamp(None, 0) == 1`).
        let mut state = PersistedRoomSession::EMPTY;
        let login_ts = room_tx_timestamp(None, state.last_room_ts);
        login_direct(&mut double, &client, &server, b"guest-pw", login_ts);
        state.record_sent_timestamp(login_ts);

        // Still unsynced: the post must succeed too.
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let post_ts = room_tx_timestamp(None, state.last_room_ts);
        let mut out = [0u8; MAX_POST_FRAME_LEN];
        let (n, expected_ack) = encode_room_post_checked(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            post_ts,
            state.last_room_ts,
            b"hello, unsynced",
            &client.pubkey,
            None,
            &mut out,
        )
        .expect("a post must succeed with clock_synced == false");

        let ack = double
            .handle_post(&client.pubkey, &out[2..n])
            .expect("the double must store and ACK an unsynced-but-monotonic post");
        assert_eq!(ack, expected_ack);
        state.record_sent_timestamp(post_ts);
    }

    /// REGRESSION (F4): `sync_since` must advance the same way
    /// `last_room_ts` already does — a lower-timestamped push (retry,
    /// reorder) must never rewind the watermark. Before this fix
    /// `handle_room_push_frame` assigned `sync_since` unconditionally, so a
    /// rewind here would have made the next keep-alive's `force_since`
    /// re-drain posts the server already delivered.
    #[test]
    fn record_synced_post_ts_never_regresses() {
        let mut state = PersistedRoomSession::EMPTY;
        state.record_synced_post_ts(2000);
        assert_eq!(state.sync_since, 2000);
        state.record_synced_post_ts(500); // smaller (retry/reorder): ignored
        assert_eq!(
            state.sync_since, 2000,
            "a lower post_ts must not rewind sync_since"
        );
        state.record_synced_post_ts(2001);
        assert_eq!(state.sync_since, 2001);
    }

    // ── Session-store erase durability (FINDING G) ──────────────────────────

    #[test]
    fn room_session_persist_is_current_matches_only_the_remembered_epoch() {
        assert!(room_session_persist_is_current(0, 0));
        assert!(room_session_persist_is_current(7, 7));
        assert!(!room_session_persist_is_current(0, 1));
        assert!(!room_session_persist_is_current(1, 0));
    }

    #[test]
    fn next_room_session_epoch_advances_and_wraps() {
        assert_eq!(next_room_session_epoch(0), 1);
        assert_eq!(next_room_session_epoch(254), 255);
        assert_eq!(next_room_session_epoch(255), 0);
    }

    /// REGRESSION (FINDING G): a `DEL_ROOM`/`ADD_ROOM` erase, followed by a
    /// re-add, must survive a live `RoomRuntime` that has no idea the erase
    /// happened — WITHOUT an intervening reboot. This models the exact
    /// mechanism `firmware/src/room_session.rs` implements in hardware (a
    /// tiny fake NVS store standing in for `EspNvs`, driven through the same
    /// pure decisions this module exposes), end to end:
    ///
    /// 1. Boot: a room's dedicated store already holds a stale session and
    ///    epoch 0 — `RoomRuntime` remembers `remembered_epoch = 0`.
    /// 2. `admin_server` handles a re-add: erases the blob AND bumps the
    ///    epoch to 1 (`delete_room_session`'s contract).
    /// 3. The live (still epoch-0) runtime reacts to an in-flight event
    ///    (e.g. a stall) and tries to persist its OLD in-memory session —
    ///    `room_session_persist_is_current` must refuse the write.
    /// 4. The freshly reset `RoomExtra` seed — not the stale blob — is what
    ///    the NEXT boot resumes from, because nothing re-created the blob.
    #[test]
    fn erase_survives_a_live_runtime_without_an_intervening_reboot() {
        // A minimal in-memory stand-in for the two `mc_room` NVS keys real
        // hardware persists (`r{:02x}` session blob, `x{:02x}` epoch byte).
        struct FakeRoomStore {
            blob: Option<PersistedRoomSession>,
            epoch: u8,
        }

        let mut store = FakeRoomStore {
            blob: Some(PersistedRoomSession {
                permissions: RoomPermission::ReadWrite as u8,
                sync_since: 999_999, // stale watermark a re-add must not resume from
                out_path: [0xAAu8; MAX_PATH_SIZE],
                out_path_len: 4,
                last_room_ts: 0,
                route_known: true,
            }),
            epoch: 0,
        };

        // 1. Boot resumes from the stale blob (pre-existing FINDING D
        // behaviour, unchanged) and remembers the epoch it saw.
        let mut runtime_session = store.blob.expect("boot resume seeds from the stale blob");
        let remembered_epoch = store.epoch;
        assert_eq!(remembered_epoch, 0);

        // 2. admin_server's re-add: erase the blob, bump the epoch — mirrors
        // `delete_room_session`'s two effects exactly.
        store.blob = None;
        store.epoch = next_room_session_epoch(store.epoch);
        assert_eq!(store.epoch, 1);

        // The freshly reset RoomExtra seed a re-add produces — this is what
        // admin_server.rs:566-569 promises a re-add resets to.
        let fresh_seed = PersistedRoomSession::EMPTY;

        // 3. The stale, still-epoch-0 runtime mutates its OWN in-memory
        // session (e.g. a stall-triggered invalidation) and tries to
        // persist it — this is the exact resurrection this fix closes.
        runtime_session.sync_since = 999_998; // any further stale mutation
        let persist_is_current = room_session_persist_is_current(remembered_epoch, store.epoch);
        assert!(
            !persist_is_current,
            "a stale runtime must not be allowed to persist after an erase bumped the epoch"
        );
        if persist_is_current {
            store.blob = Some(runtime_session); // would be the bug: never reached
        }

        // The erase survived: the store still holds no blob for this room.
        assert!(
            store.blob.is_none(),
            "the erase must survive the live runtime without an intervening reboot"
        );

        // 4. Next boot resumes from the fresh seed, exactly as
        // admin_server.rs's re-add promise requires — not the stale
        // sync_since the pre-fix defect would have resurrected.
        let next_boot_session = store.blob.unwrap_or(fresh_seed);
        assert_eq!(next_boot_session, fresh_seed);
        assert_eq!(next_boot_session.sync_since, 0);
    }

    /// REGRESSION (F5): `NotSignedPlain` — and ONLY `NotSignedPlain` — must
    /// classify as a misroute. `firmware/src/main.rs::handle_room_push_frame`
    /// (untestable on host — see that fn's doc) delegates its fall-through
    /// decision to this predicate specifically so the decision itself is
    /// pinned by a real, running test rather than by comment alone.
    #[test]
    fn is_room_push_misroute_true_only_for_not_signed_plain() {
        assert!(is_room_push_misroute(&RoomSessionError::Room(
            RoomCodecError::NotSignedPlain
        )));

        // Every other error is a genuinely corrupt/hostile push, not a
        // misrouted plain DM — must NOT fall through.
        assert!(!is_room_push_misroute(&RoomSessionError::Room(
            RoomCodecError::TruncatedPayload
        )));
        assert!(!is_room_push_misroute(&RoomSessionError::Room(
            RoomCodecError::LoginRejected(1)
        )));
        assert!(!is_room_push_misroute(&RoomSessionError::Room(
            RoomCodecError::Codec(CodecError::MacMismatch)
        )));
        assert!(!is_room_push_misroute(&RoomSessionError::Codec(
            CodecError::TruncatedPayload
        )));
        assert!(!is_room_push_misroute(&RoomSessionError::NotLoginReply));
    }

    /// REGRESSION: a room push/login-reply addressed to another member (a
    /// `dest_hash` mismatch) must classify as not-for-us so
    /// `firmware/src/main.rs::handle_room_push_frame`/
    /// `handle_room_login_response` never attempt a decode that is
    /// guaranteed to fail the MAC and log a misleading WARN — see
    /// `is_room_frame_for_us`'s doc.
    #[test]
    fn is_room_frame_for_us_matches_only_our_dest_hash() {
        assert!(is_room_frame_for_us(&[0x42, 0x99, 0, 0], 0x42));
        assert!(!is_room_frame_for_us(&[0x43, 0x99, 0, 0], 0x42));
    }

    #[test]
    fn is_room_frame_for_us_treats_an_empty_payload_as_not_for_us() {
        // No `dest_hash` byte at all reads as `0`, which mismatches every
        // `our_pub_hash` other than the vanishingly unlikely `0x00` — must
        // not panic, and must not be treated as addressed to us.
        assert!(!is_room_frame_for_us(&[], 0x42));
        assert!(is_room_frame_for_us(&[], 0x00));
    }

    // ── Sender-render parity: room_post_sender_label ────────────────────────

    #[test]
    fn room_post_sender_label_uses_the_resolved_contact_name_when_known() {
        assert_eq!(
            room_post_sender_label(Some("Alice"), &[0x11, 0x22, 0x33, 0x44]),
            "Alice"
        );
    }

    #[test]
    fn room_post_sender_label_falls_back_to_hex_when_the_poster_is_not_a_contact() {
        // A room member need not be a contact of THIS device (`policy::
        // PolicyFilter`'s "no auto-discovery" invariant — contacts never get
        // added from the air) — the label must still be something, never
        // blank, so every room post still gets a bold sender prefix.
        assert_eq!(
            room_post_sender_label(None, &[0xAB, 0xCD, 0xEF, 0x01]),
            "abcdef01"
        );
    }

    #[test]
    fn room_post_sender_label_falls_back_to_hex_for_an_empty_display_name() {
        // A provisioned contact with no display name set (`display_name_len
        // == 0`) resolves to `Some("")` at the caller — must fall back the
        // same as `None`, not render a blank/empty bold prefix.
        assert_eq!(
            room_post_sender_label(Some(""), &[0x00, 0x01, 0x02, 0x03]),
            "00010203"
        );
    }

    // ── Phase A: encode_room_post_checked's monotonic-timestamp guard ──────

    #[test]
    fn encode_room_post_checked_rejects_equal_and_lesser_timestamps() {
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut out = [0u8; MAX_POST_FRAME_LEN];

        assert_eq!(
            encode_room_post_checked(
                &shared,
                server.pub_hash(),
                client.pub_hash(),
                1000,
                1000, // equal: the "silently discarded as a retry" trap
                b"hi",
                &client.pubkey,
                None,
                &mut out,
            ),
            Err(RoomPostError::NonMonotonicTimestamp)
        );
        assert_eq!(
            encode_room_post_checked(
                &shared,
                server.pub_hash(),
                client.pub_hash(),
                999,
                1000, // lesser: outright replay
                b"hi",
                &client.pubkey,
                None,
                &mut out,
            ),
            Err(RoomPostError::NonMonotonicTimestamp)
        );
    }

    #[test]
    fn encode_room_post_checked_accepts_strictly_greater_and_round_trips_through_double() {
        let (client, server) = make_pair();
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut out = [0u8; MAX_POST_FRAME_LEN];
        let (n, expected_ack) = encode_room_post_checked(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            2000,
            1000,
            b"a genuinely new post",
            &client.pubkey,
            None,
            &mut out,
        )
        .expect("candidate_ts > last_room_ts must encode");

        // The frame is a real, wire-valid flood TXT_MSG the double accepts —
        // strip the 2-byte outer header/path_len this function prepends
        // before handing the DM payload to the double, mirroring how
        // `on_receive` peels the same prefix off in production.
        assert_eq!(
            out[0],
            Header::new(RouteType::Flood, PayloadType::TxtMsg).0,
            "post frame must be flood-routed, matching every other DM send"
        );
        let ack = double
            .handle_post(&client.pubkey, &out[2..n])
            .expect("ReadWrite client's post must be accepted by the double");
        assert_eq!(
            ack, expected_ack,
            "double's ack must match this function's computed ack_hash"
        );
    }

    // ── Phase C: route-direct keep-alive framing ────────────────────────────

    /// `meshcadet-room-notify-suppression-full-enumeration-fix`: an empty
    /// `out_path` is a ZERO-HOP route (the room server is a direct radio
    /// neighbour), not a missing one. This test previously asserted the
    /// opposite — that conflation is the defect: it made a bench-topology
    /// room permanently un-keep-alive-able, so the drain window's only
    /// closer never ran and inbound posts were silently absorbed.
    #[test]
    fn encode_room_direct_prefix_encodes_a_zero_hop_route() {
        let mut out = [0u8; 8];
        let n = encode_room_direct_prefix(PayloadType::Req, &[], &mut out)
            .expect("a zero-hop route is a learned route and must encode");
        assert_eq!(n, 2, "header + path_len byte, no path bytes");
        let header = Header(out[0]);
        assert_eq!(
            header.route_type(),
            Some(RouteType::Direct),
            "a zero-hop route is still route-direct — MyMesh.cpp:536 ignores a flooded keep-alive"
        );
        assert_eq!(header.payload_type(), Some(PayloadType::Req));
        assert_eq!(PathLen(out[1]).hop_count(), 0);
    }

    #[test]
    fn encode_room_direct_prefix_refuses_an_over_long_path() {
        let mut out = [0u8; 128];
        assert_eq!(
            encode_room_direct_prefix(PayloadType::Req, &[0u8; 64], &mut out),
            None,
            "64 hops exceeds PathLen's 63-hop range — the one remaining refusal"
        );
    }

    #[test]
    fn encode_room_keep_alive_frame_is_never_flood_routed() {
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let out_path = [0xABu8, 0xCD];

        let mut out = [0u8; MAX_KEEP_ALIVE_FRAME_LEN];
        let n = encode_room_keep_alive_frame(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            &out_path,
            5000,
            0,
            &mut out,
        )
        .expect("a learned out_path must encode");

        let header = Header(out[0]);
        assert_eq!(
            header.route_type(),
            Some(RouteType::Direct),
            "a room keep-alive must NEVER be flood-routed (MyMesh.cpp:536 ignores one)"
        );
        assert_eq!(header.payload_type(), Some(PayloadType::Req));
        let path_len = PathLen(out[1]);
        assert_eq!(path_len.hop_count(), 2);
        assert_eq!(&out[2..4], &out_path);

        // Round trip through the double: strip the same prefix production's
        // `on_receive` would peel off before forwarding the DM payload.
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        let ack = double
            .handle_keep_alive(&client.pubkey, &out[4..n])
            .expect("keep-alive must be accepted");
        assert_eq!(
            decode_keep_alive_ack(&ack).unwrap().ack_hash,
            keep_alive_ack_hash(5000, 0, &client.pubkey)
        );
    }

    /// The HIL topology (`meshcadet-room-notify-suppression-full-enumeration-
    /// fix`): the room server is the device's direct radio neighbour, so its
    /// PATH-return teaches a zero-hop route. A keep-alive over that route
    /// must encode AND be accepted — this is the frame whose absence left
    /// the drain window with no closer at all.
    #[test]
    fn encode_room_keep_alive_frame_over_a_zero_hop_route() {
        let (client, server) = make_pair();
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut out = [0u8; MAX_KEEP_ALIVE_FRAME_LEN];
        let n = encode_room_keep_alive_frame(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            &[], // zero-hop: server is a direct neighbour
            5000,
            0,
            &mut out,
        )
        .expect("a zero-hop route must produce a keep-alive frame");

        assert_eq!(Header(out[0]).route_type(), Some(RouteType::Direct));
        assert_eq!(PathLen(out[1]).hop_count(), 0);

        // Same round trip as the multi-hop test above, with the 2-byte
        // (header + path_len, no path bytes) prefix peeled instead of 4.
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        let ack = double
            .handle_keep_alive(&client.pubkey, &out[2..n])
            .expect("a zero-hop-routed keep-alive must be accepted");
        assert_eq!(
            decode_keep_alive_ack(&ack).unwrap().ack_hash,
            keep_alive_ack_hash(5000, 0, &client.pubkey)
        );
    }

    #[test]
    fn keep_alive_force_since_recovers_a_stalled_sync() {
        // Phase C's stall-recovery bullet: a nonzero force_since force-updates
        // the server's view of this client's sync_since, letting the client
        // rewind (recover posts it never got pushed) without a fresh login.
        // Driven directly through `protocol::room::encode_keep_alive` (this
        // module's own `encode_room_keep_alive_frame` is exercised for its
        // route-direct FRAMING by `encode_room_keep_alive_frame_is_never_
        // flood_routed`, above; this test is about the `force_since`
        // VALUE's effect on the server, which composes with either encoder).
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0x90u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);

        double.seed_post(&other_author.pubkey, 5000, b"missed post");

        // Drain it normally first, so the server's sync_since has already
        // moved past 5000 — simulating a client that legitimately received
        // everything, then later wants to force a re-drain from an earlier
        // point (e.g. after losing local history).
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let mut wire = [0u8; 256];
        let n = double
            .push_next(&client.pubkey, &mut wire)
            .expect("the seeded post must be eligible");
        let mut pt = [0u8; 256];
        let (_dest, _src, push) = decode_room_push(&shared, &wire[..n], &mut pt).unwrap();
        let ack = room_push_ack_hash(
            push.post_ts,
            push.attempt,
            push.push_body(&pt),
            &client.pubkey,
        );
        assert!(double.handle_ack(&client.pubkey, &ack));
        assert_eq!(double.client_sync_since(&client.pubkey), Some(5000));

        // A keep-alive with force_since == the current watermark: no-op on
        // the unsynced count (nothing new becomes eligible).
        let mut raw = [0u8; 64];
        let raw_n = protocol::room::encode_keep_alive(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            6000,
            5000,
            &mut raw,
        );
        let ka_ack = double
            .handle_keep_alive(&client.pubkey, &raw[..raw_n])
            .expect("keep-alive must be accepted");
        assert_eq!(
            decode_keep_alive_ack(&ka_ack).unwrap().unsynced_count,
            0,
            "force_since==current watermark: no new unsynced posts"
        );
        assert_eq!(double.client_sync_since(&client.pubkey), Some(5000));

        // Force further BACK, past the post's own timestamp: it becomes
        // re-eligible for push, proving the rewind actually recovers it —
        // the concrete "recover a stalled sync" behaviour this bullet pins.
        let raw_n2 = protocol::room::encode_keep_alive(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            7000,
            1000,
            &mut raw,
        );
        let ka_ack2 = double
            .handle_keep_alive(&client.pubkey, &raw[..raw_n2])
            .expect("keep-alive must be accepted");
        assert_eq!(
            decode_keep_alive_ack(&ka_ack2).unwrap().unsynced_count,
            1,
            "force_since=1000 rewinds past the post at ts=5000: it is unsynced again"
        );
        let mut wire2 = [0u8; 256];
        assert!(
            double.push_next(&client.pubkey, &mut wire2).is_some(),
            "force_since must have made the already-delivered post re-eligible for push"
        );
    }

    // ── Keep-alive: reconnect-stall detector ─────────────────────────────

    #[test]
    fn stall_detector_never_trips_while_acks_keep_arriving() {
        let mut session = PersistedRoomSession::EMPTY;
        session.out_path_len = 2;
        let mut stall = RoomKeepAliveStall::new();
        for _ in 0..(KEEP_ALIVE_STALL_THRESHOLD as u32 * 5) {
            assert!(
                !stall.on_tick(false, &mut session),
                "an ACKed tick must never invalidate out_path"
            );
        }
        assert_eq!(
            session.out_path_len, 2,
            "a session receiving ACKs normally must never spuriously re-flood"
        );
        assert_eq!(stall.missed(), 0);
    }

    #[test]
    fn stall_detector_invalidates_out_path_exactly_at_the_threshold() {
        let mut session = PersistedRoomSession::EMPTY;
        session.out_path_len = 2;
        let mut stall = RoomKeepAliveStall::new();
        for i in 1..KEEP_ALIVE_STALL_THRESHOLD {
            assert!(
                !stall.on_tick(true, &mut session),
                "miss {i}/{KEEP_ALIVE_STALL_THRESHOLD} must not yet invalidate out_path"
            );
            assert_eq!(
                session.out_path_len, 2,
                "out_path survives before the threshold"
            );
        }
        assert!(
            stall.on_tick(true, &mut session),
            "the {KEEP_ALIVE_STALL_THRESHOLD}th consecutive miss must invalidate out_path"
        );
        assert_eq!(
            session.out_path_len, 0,
            "out_path must be zeroed on stall detection"
        );
        assert_eq!(
            stall.missed(),
            0,
            "the counter itself resets once it fires, for the session the relearn produces"
        );
    }

    #[test]
    fn stall_detector_reset_clears_a_partial_miss_streak() {
        // The miss-counter reset condition, isolated from any ACK/post/login
        // plumbing: a streak that was interrupted must need a FULL fresh
        // threshold's worth of misses to trip, not just one more.
        let mut session = PersistedRoomSession::EMPTY;
        session.out_path_len = 2;
        let mut stall = RoomKeepAliveStall::new();
        assert!(!stall.on_tick(true, &mut session)); // one miss
        stall.reset();
        for _ in 1..KEEP_ALIVE_STALL_THRESHOLD {
            assert!(!stall.on_tick(true, &mut session));
        }
        assert_eq!(
            session.out_path_len, 2,
            "a reset streak needs a full fresh threshold to trip, not the pre-reset remainder"
        );
    }

    #[test]
    fn stall_then_relearn_recovers_backlog_without_reboot() {
        // This mission's core acceptance bullet, end to end: a changed-path
        // reconnect recovers WITHOUT reboot. `RoomKeepAliveStall` detects the
        // stall and zeroes `out_path_len`; a re-flood login (modelled here
        // via the double's `handle_login`, exactly like `login_direct`)
        // relearns the session; and the resumed keep-alive's `force_since`
        // re-affirms the watermark BEFORE any push retry, so the server's
        // queue does not re-deliver a post the client already has (dedup
        // stays intact) while still recovering the one it genuinely missed.
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0xB0u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);

        let outcome = login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        let mut session = PersistedRoomSession::EMPTY;
        session.apply_login_outcome(&outcome);
        // Simulate an earlier PATH-return having taught a route (the
        // double's direct-RESPONSE login form never carries one — see
        // `decode_login_path_return_records_permission_and_learns_out_path`
        // for that leg's own coverage).
        session.out_path[..2].copy_from_slice(&[0xAB, 0xCD]);
        session.out_path_len = 2;
        let mut stall = RoomKeepAliveStall::new();
        let shared = client.ecdh_shared_secret(&server.pubkey);

        // Drain one post normally, before anything goes wrong.
        double.seed_post(&other_author.pubkey, 2000, b"already delivered");
        let mut wire = [0u8; 256];
        let n = double
            .push_next(&client.pubkey, &mut wire)
            .expect("the seeded post must be eligible");
        let mut pt = [0u8; 256];
        let (_dest, _src, push) = decode_room_push(&shared, &wire[..n], &mut pt).unwrap();
        let ack = room_push_ack_hash(
            push.post_ts,
            push.attempt,
            push.push_body(&pt),
            &client.pubkey,
        );
        assert!(double.handle_ack(&client.pubkey, &ack));
        session.record_synced_post_ts(push.post_ts); // mirrors `handle_room_push_frame`'s watermark update
        stall.reset(); // mirrors the inbound-post reset condition
        assert_eq!(double.client_sync_since(&client.pubkey), Some(2000));

        // A routine keep-alive succeeds — Case A / "no spurious re-flood".
        let mut raw = [0u8; 64];
        let ka_n = encode_keep_alive(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            2100,
            0,
            &mut raw,
        );
        let ka_ack = double
            .handle_keep_alive(&client.pubkey, &raw[..ka_n])
            .expect("routine keep-alive must be accepted");
        assert_eq!(decode_keep_alive_ack(&ka_ack).unwrap().unsynced_count, 0);
        assert!(!stall.on_tick(false, &mut session));
        assert_eq!(
            session.out_path_len, 2,
            "a live route must survive a routine keep-alive"
        );

        // The path changes: the server attempts a push right as the route
        // dies (it has no way to know), then every subsequent keep-alive
        // vanishes — nothing reaches `double` at all, exactly what a dead
        // `out_path` means on the wire.
        double.seed_post(&other_author.pubkey, 3000, b"missed during the stall");
        let mut stuck_wire = [0u8; 256];
        assert!(
            double.push_next(&client.pubkey, &mut stuck_wire).is_some(),
            "the server attempts the push (it has no way to know the route just died)"
        );

        for i in 1..KEEP_ALIVE_STALL_THRESHOLD {
            assert!(
                !stall.on_tick(true, &mut session),
                "miss {i}/{KEEP_ALIVE_STALL_THRESHOLD} must not yet invalidate out_path"
            );
            assert_eq!(session.out_path_len, 2);
        }
        assert!(
            stall.on_tick(true, &mut session),
            "the {KEEP_ALIVE_STALL_THRESHOLD}th consecutive miss must invalidate out_path"
        );
        assert_eq!(
            session.out_path_len, 0,
            "out_path must be zeroed on stall detection"
        );
        assert!(
            !session.has_route(),
            "and the session must no longer consider a route known — the hop count alone \
             cannot say that (a zero-hop route is a real route)"
        );
        assert_eq!(stall.missed(), 0);

        // Relearn: `!has_route()` routes `firmware::main`'s scheduler
        // to re-flood the login. The double's simplified login helper
        // always claims `sync_since=0` in its ANON_REQ (unlike production
        // firmware, which sends the real persisted watermark) —
        // deliberately exercising the pessimistic case where the server's
        // own view of `sync_since` regresses on relogin, which is exactly
        // the case `force_since` exists to correct.
        let relearn = login_direct(&mut double, &client, &server, b"guest-pw", 4000);
        // Teach a NEW (changed) path through the real API rather than
        // poking the fields, so `out_path_len` and `route_known` cannot
        // drift into a state the firmware can never actually be in.
        let mut new_path = [0u8; MAX_PATH_SIZE];
        new_path[..3].copy_from_slice(&[0x11, 0x22, 0x33]);
        session.apply_login_outcome(&RoomLoginOutcome {
            permissions: relearn.permissions,
            out_path: Some((new_path, 3)),
            server_ts: relearn.server_ts,
        });
        assert!(session.has_route(), "the relearn taught a route again");
        stall.reset();
        assert_eq!(
            double.client_sync_since(&client.pubkey),
            Some(0),
            "the double's login helper regresses sync_since to 0 on relogin"
        );

        // The resumed keep-alive carries `force_since = session.sync_since`
        // (this mission's fix, not the routine `0`) — re-affirming the
        // watermark BEFORE any push retry.
        let mut raw2 = [0u8; 64];
        let ka_n2 = encode_keep_alive(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            4100,
            session.sync_since,
            &mut raw2,
        );
        let ka_ack2 = double
            .handle_keep_alive(&client.pubkey, &raw2[..ka_n2])
            .expect("the resumed keep-alive must be accepted");
        assert_eq!(
            decode_keep_alive_ack(&ka_ack2).unwrap().unsynced_count,
            1,
            "only the genuinely-missed post is outstanding"
        );
        assert_eq!(
            double.client_sync_since(&client.pubkey),
            Some(2000),
            "force_since corrected the server's regressed watermark"
        );
        assert!(!stall.on_tick(false, &mut session));

        // The backlog drains: exactly the missed post, not a duplicate of
        // the already-delivered one.
        let mut retry_wire = [0u8; 256];
        let retry_n = double
            .push_next(&client.pubkey, &mut retry_wire)
            .expect("the missed post must now be eligible");
        let mut pt2 = [0u8; 256];
        let (_dest2, _src2, push2) =
            decode_room_push(&shared, &retry_wire[..retry_n], &mut pt2).unwrap();
        assert_eq!(
            push2.post_ts, 3000,
            "the genuinely-missed post, not a re-delivery of the already-acked one"
        );
        let ack2 = room_push_ack_hash(
            push2.post_ts,
            push2.attempt,
            push2.push_body(&pt2),
            &client.pubkey,
        );
        assert!(double.handle_ack(&client.pubkey, &ack2));
        assert_eq!(
            double.client_sync_since(&client.pubkey),
            Some(3000),
            "sync_since advances past the recovered post — dedup/backlog intact"
        );
    }

    // ── Phase D: session-phase notification classification ─────────────────

    #[test]
    fn drain_of_32_posts_yields_exactly_one_aggregate_of_32() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        for _ in 0..32 {
            let outcome = RoomPushOutcome {
                ack_hash: [0; 4],
                post_ts: 0,
                entry: Some(HistoryEntry {
                    sender_hash: 0,
                    msg_type: HistoryMsgType::Dm,
                    timestamp: 0,
                    text: [0; MAX_HISTORY_TEXT_LEN],
                    text_len: 0,
                }),
                author_pubkey_prefix: [0; 4],
            };
            assert_eq!(phase.on_push_outcome(&outcome, 0), RoomNotification::None);
        }
        assert_eq!(
            phase.on_keep_alive_ack(0, 0),
            Some(RoomNotification::Aggregate { count: 32 })
        );
        // Idempotent: a second unsynced=0 report with nothing new drained
        // fires nothing (the window is already closed).
        assert_eq!(phase.on_keep_alive_ack(0, 0), None);
    }

    #[test]
    fn live_post_after_drain_closes_gets_full_parity() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(
            phase.on_keep_alive_ack(0, 0),
            None,
            "nothing drained: no aggregate"
        );
        assert!(!phase.is_draining());

        let outcome = RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        };
        assert_eq!(phase.on_push_outcome(&outcome, 0), RoomNotification::Live);
    }

    #[test]
    fn live_post_during_a_slow_drain_is_still_classified_as_draining() {
        // The test that kills a naive count/timer heuristic: feed MORE than
        // 32 posts (a count heuristic would have flipped to "live" well
        // before this) while the drain window is still legitimately open
        // (no keep-alive has yet reported unsynced=0) — every single one
        // must still classify as None (folded into the eventual aggregate),
        // never as a standalone Live notification. All well inside
        // `DRAIN_WINDOW_STALL_TIMEOUT_MS`, so the stall escape hatch must
        // not fire either.
        let mut phase = RoomSyncPhase::new_after_login(0);
        let fresh_entry = || RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        };
        for i in 0..40 {
            assert_eq!(
                phase.on_push_outcome(&fresh_entry(), i * 1_000),
                RoomNotification::None
            );
        }
        assert!(
            phase.is_draining(),
            "40 posts in is still no reason to leave the drain phase — only a keep-alive ACK can"
        );
        assert_eq!(
            phase.on_keep_alive_ack(0, 40_000),
            Some(RoomNotification::Aggregate { count: 40 })
        );
    }

    #[test]
    fn dedup_hit_is_neither_counted_nor_notified() {
        // A replayed push (`entry: None`) must not inflate the drain
        // aggregate's count, and must not itself fire a notification —
        // a re-drain after reboot must not duplicate history OR re-notify.
        let mut phase = RoomSyncPhase::new_after_login(0);
        let dup = RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: None,
            author_pubkey_prefix: [0; 4],
        };
        assert_eq!(phase.on_push_outcome(&dup, 0), RoomNotification::None);
        // Nothing was actually drained — closing the window now fires no
        // aggregate at all (count is 0).
        assert_eq!(phase.on_keep_alive_ack(0, 0), None);
    }

    #[test]
    fn keep_alive_ack_with_nonzero_unsynced_count_keeps_draining() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(
            phase.on_keep_alive_ack(5, 0),
            None,
            "still draining: not yet 0"
        );
        assert!(phase.is_draining());
    }

    #[test]
    fn keep_alive_ack_with_nonzero_count_resets_the_stall_clock() {
        // A slow-but-genuinely-progressing drain: a keep-alive round-trip
        // DOES complete, just with backlog still outstanding. That ACK must
        // reset `DRAIN_WINDOW_STALL_TIMEOUT_MS`'s clock, so a post arriving
        // just past the ORIGINAL window-open time — but well within the
        // timeout measured from this fresh ACK — must still be silently
        // folded, not force-closed.
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(
            phase.on_keep_alive_ack(3, DRAIN_WINDOW_STALL_TIMEOUT_MS - 1),
            None
        );
        assert!(phase.is_draining());

        let outcome = RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        };
        assert_eq!(
            phase.on_push_outcome(&outcome, DRAIN_WINDOW_STALL_TIMEOUT_MS + 1),
            RoomNotification::None,
            "the nonzero-count ACK reset the stall clock — this post is only 2ms past it, not \
             past a fresh full timeout"
        );
    }

    #[test]
    fn post_after_stall_timeout_with_no_keep_alive_evidence_force_closes_and_notifies() {
        // This mission's own defect, in miniature: the window's only normal
        // closer (a keep-alive ACK) never arrives at all — modelling the HIL
        // capture's `out_path` that never gets learned, so no keep-alive is
        // ever even sent. A post landing once `DRAIN_WINDOW_STALL_TIMEOUT_MS`
        // has elapsed since window-open, with zero keep-alive evidence in
        // between, must force-close the window and notify for the whole
        // backlog absorbed — not silently append forever.
        let mut phase = RoomSyncPhase::new_after_login(0);
        let entry = || {
            Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            })
        };

        assert_eq!(
            phase.on_push_outcome(
                &RoomPushOutcome {
                    ack_hash: [0; 4],
                    post_ts: 0,
                    entry: entry(),
                    author_pubkey_prefix: [0; 4],
                },
                1_000,
            ),
            RoomNotification::None,
            "well within the stall timeout: ordinary silent drain behaviour"
        );

        assert_eq!(
            phase.on_push_outcome(
                &RoomPushOutcome {
                    ack_hash: [0; 4],
                    post_ts: 0,
                    entry: entry(),
                    author_pubkey_prefix: [0; 4],
                },
                DRAIN_WINDOW_STALL_TIMEOUT_MS,
            ),
            RoomNotification::Aggregate { count: 2 },
            "the round-trip that was supposed to close this window never completed — the stall \
             timeout must force it closed and fire the notification surface for the whole \
             backlog absorbed, not leave it appended with no badge/tone/blink forever"
        );
        assert!(
            !phase.is_draining(),
            "the forced close must leave the window closed, not reopen it"
        );

        assert_eq!(
            phase.on_push_outcome(
                &RoomPushOutcome {
                    ack_hash: [0; 4],
                    post_ts: 0,
                    entry: entry(),
                    author_pubkey_prefix: [0; 4],
                },
                DRAIN_WINDOW_STALL_TIMEOUT_MS + 5_000,
            ),
            RoomNotification::Live,
            "after the forced close, every subsequent post gets full live parity"
        );
    }

    #[test]
    fn scheduler_tick_flushes_a_single_absorbed_post_with_no_successor_ever_arriving() {
        // `meshcadet-room-drain-window-out-path-never-learned-fix`'s own
        // scenario: `out_path` is NEVER learned (no login round-trip
        // completes), so no keep-alive is ever sent and
        // `note_closer_failed` is never reachable either. The session
        // absorbs exactly one post and then goes quiet forever — the ONLY
        // thing left that can ever flush it is a periodic scheduler tick,
        // never another post.
        let mut phase = RoomSyncPhase::new_after_login(0);
        let outcome = RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        };
        assert_eq!(
            phase.on_push_outcome(&outcome, 1_000),
            RoomNotification::None,
            "the one post absorbed while draining, well within the stall bound"
        );

        // A tick well before the bound must not flush prematurely — this is
        // NOT a bare timer/count heuristic, just an elapsed-time floor.
        // (`meshcadet-room-notify-suppression-full-enumeration-fix` retimed
        // this: with a post already suppressed, the binding bound is now
        // `DRAIN_SUPPRESSION_CEILING_MS` from THAT post, not the looser
        // closer-health `DRAIN_WINDOW_STALL_TIMEOUT_MS` from window-open.)
        assert_eq!(
            phase.on_scheduler_tick(1_000 + DRAIN_SUPPRESSION_CEILING_MS / 2),
            None,
            "still within the suppression ceiling — nothing to flush yet"
        );
        assert!(
            phase.is_draining(),
            "must still be draining before the bound elapses"
        );

        // No second post ever arrives — advance simulated time past the
        // bound via the scheduler's own tick alone.
        assert_eq!(
            phase.on_scheduler_tick(1_000 + DRAIN_SUPPRESSION_CEILING_MS),
            Some(RoomNotification::Aggregate { count: 1 }),
            "the scheduler's own periodic tick, independent of any post or keep-alive event, \
             must force-close the window and flush the one post absorbed — this is the sibling \
             `meshcadet-room-post-still-no-notify-hil` left open: neither `on_post_received` \
             (needs a post) nor `note_closer_failed` (needs a learned `out_path`) can ever fire \
             again for this session"
        );
        assert!(
            !phase.is_draining(),
            "the forced close must leave the window closed"
        );

        // Idempotent: a further tick after the window already closed raises
        // nothing more.
        assert_eq!(
            phase.on_scheduler_tick(DRAIN_WINDOW_STALL_TIMEOUT_MS * 2),
            None,
            "the window is already closed — nothing left to announce"
        );
    }

    // ── The suppression ceiling: bounded regardless of the closer ───────────

    /// Builds the push outcome the ceiling tests feed in — a genuinely new
    /// post (not a dedup hit), which is all `RoomSyncPhase` looks at.
    fn new_post() -> RoomPushOutcome {
        RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        }
    }

    /// **The HIL capture this mission was opened on, replayed at the
    /// classifier.** Boot login at t≈7.7 s teaches a zero-hop route that the
    /// firmware misread as no route; no keep-alive is therefore ever sent,
    /// so `on_keep_alive_ack` and `note_closer_failed` are both structurally
    /// unreachable; the tester's single post lands at t=68 s and nothing
    /// follows it. Before `DRAIN_SUPPRESSION_CEILING_MS` the earliest
    /// possible badge/tone/blink was `DRAIN_WINDOW_STALL_TIMEOUT_MS`
    /// (5 minutes) after window-open — which is what the tester experienced
    /// as "it never notifies".
    #[test]
    fn hil_capture_single_post_notifies_within_the_suppression_ceiling() {
        let window_open_ms = 7_734;
        let post_ms = 67_964;
        let mut phase = RoomSyncPhase::new_after_login(window_open_ms);

        assert_eq!(
            phase.on_push_outcome(&new_post(), post_ms),
            RoomNotification::None,
            "the first post of an open drain window is still folded in — aggregation is not \
             what broke; never flushing is"
        );

        // Nothing else ever happens: no post, no keep-alive, no login. Only
        // the scheduler's own tick runs.
        let mut fired_at = None;
        let mut now = post_ms;
        while now <= window_open_ms + DRAIN_WINDOW_STALL_TIMEOUT_MS {
            if let Some(n) = phase.on_scheduler_tick(now) {
                fired_at = Some((now, n));
                break;
            }
            now += 1_000; // the dispatcher loop ticks far faster than this
        }

        let (fired_ms, notification) =
            fired_at.expect("the aggregate must fire without any closer event at all");
        assert_eq!(
            notification,
            RoomNotification::Aggregate { count: 1 },
            "exactly one aggregate for the one post absorbed"
        );
        assert!(
            fired_ms - post_ms <= DRAIN_SUPPRESSION_CEILING_MS + 1_000,
            "the post must notify within the ceiling of its own arrival ({} ms), not {} ms later",
            DRAIN_SUPPRESSION_CEILING_MS,
            fired_ms - post_ms,
        );
        assert!(
            fired_ms < window_open_ms + DRAIN_WINDOW_STALL_TIMEOUT_MS,
            "and strictly sooner than the old closer-health bound, which is what made this \
             read as 'never notifies' on hardware"
        );
    }

    /// The arm no closer fix could ever have reached: the closer is
    /// perfectly HEALTHY. A server whose keep-alive ACKs keep reporting a
    /// nonzero `unsynced_count` resets `last_progress_ms` on every ACK, so
    /// `is_stalled` never trips, `note_closer_failed` never fires, and
    /// suppression was unbounded — with nothing broken anywhere.
    #[test]
    fn a_healthy_closer_that_never_reports_zero_still_flushes_at_the_ceiling() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(
            phase.on_push_outcome(&new_post(), 1_000),
            RoomNotification::None
        );

        // Keep-alive ACKs land right on schedule, every one of them proving
        // the closer alive and resetting the stall clock — including one
        // moments before the ceiling expires.
        for t in [15_000u64, 30_000, 45_000, 60_500] {
            assert_eq!(
                phase.on_keep_alive_ack(3, t),
                None,
                "a nonzero unsynced_count does not close the window (unchanged)"
            );
            assert!(phase.is_draining(), "still legitimately draining at {t}");
        }

        assert_eq!(
            phase.on_scheduler_tick(1_000 + DRAIN_SUPPRESSION_CEILING_MS),
            Some(RoomNotification::Aggregate { count: 1 }),
            "the ceiling is anchored to the first SUPPRESSED POST and reset by nothing — an \
             ACK 500 ms earlier must not buy the window another 5 minutes of silence"
        );
    }

    /// The ceiling bounds SUPPRESSION, not the window: an open window that
    /// has never absorbed anything is costing the user nothing, so it must
    /// keep waiting for its real closer rather than force-closing on a
    /// timer. (This is what keeps the fix from degenerating into the bare
    /// "count/timer heuristic" the parent Objective forbade.)
    #[test]
    fn an_idle_window_with_nothing_suppressed_is_not_force_closed_by_the_ceiling() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(
            phase.on_scheduler_tick(DRAIN_SUPPRESSION_CEILING_MS * 3),
            None,
            "nothing absorbed: nothing to announce and no reason to stop waiting"
        );
        assert!(
            phase.is_draining(),
            "the window stays open for its real closer"
        );

        // And a post arriving long after that still gets the ordinary
        // aggregation treatment, with its own fresh ceiling.
        let late = DRAIN_SUPPRESSION_CEILING_MS * 3;
        assert_eq!(
            phase.on_push_outcome(&new_post(), late),
            RoomNotification::None
        );
        assert_eq!(
            phase.on_scheduler_tick(late + DRAIN_SUPPRESSION_CEILING_MS - 1),
            None,
            "the ceiling runs from THIS post, not from window-open"
        );
        assert_eq!(
            phase.on_scheduler_tick(late + DRAIN_SUPPRESSION_CEILING_MS),
            Some(RoomNotification::Aggregate { count: 1 })
        );
    }

    /// A genuinely progressing drain is unaffected: the backlog's own
    /// keep-alive ACK closes the window first, well inside the ceiling, and
    /// fires ONE aggregate for the whole backlog — the aggregation behaviour
    /// the ceiling must not disturb.
    #[test]
    fn a_normal_drain_still_closes_on_its_keep_alive_ack_inside_the_ceiling() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        for t in [1_000u64, 2_000, 3_000] {
            assert_eq!(
                phase.on_push_outcome(&new_post(), t),
                RoomNotification::None
            );
        }
        assert_eq!(
            phase.on_keep_alive_ack(0, 15_000),
            Some(RoomNotification::Aggregate { count: 3 }),
            "one aggregate for the whole backlog, exactly as before this mission"
        );
        assert_eq!(
            phase.on_push_outcome(&new_post(), 16_000),
            RoomNotification::Live,
            "and posts after the close get full live parity"
        );
    }

    #[test]
    fn scheduler_tick_on_an_empty_backlog_closes_the_window_silently() {
        // Mirrors `on_keep_alive_ack`'s "count == 0 never reaches the
        // caller" contract: a stalled window with nothing ever absorbed
        // must still close (so it doesn't sit "draining" forever), but must
        // not manufacture a notification for zero posts.
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(
            phase.on_scheduler_tick(DRAIN_WINDOW_STALL_TIMEOUT_MS),
            None,
            "nothing was ever absorbed — nothing to announce"
        );
        assert!(
            !phase.is_draining(),
            "the window must still close on a stalled tick even with an empty backlog"
        );
    }

    #[test]
    fn scheduler_tick_is_a_no_op_once_the_window_is_already_closed() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(phase.on_keep_alive_ack(0, 100), None);
        assert!(!phase.is_draining());

        assert_eq!(
            phase.on_scheduler_tick(DRAIN_WINDOW_STALL_TIMEOUT_MS + 100),
            None,
            "a closed window has nothing left for a periodic tick to force-close"
        );
    }

    #[test]
    fn scheduler_tick_honours_note_closer_failed_the_same_as_a_post_would() {
        // The stronger, independent evidence path composes with the
        // periodic tick exactly like it already does with
        // `on_post_received` — `note_closer_failed` just needs SOME
        // closer to observe it eventually; the scheduler tick is one.
        //
        // `meshcadet-room-post-still-no-notify-hil` (landed ahead of this
        // fix on `main`) made `note_closer_failed` itself flush a
        // non-empty backlog immediately rather than deferring to the next
        // closer — so here the composition point is that the scheduler
        // tick, arriving after that immediate flush, is correctly a no-op
        // (the window is already closed) rather than re-flushing or
        // waiting out the full `DRAIN_WINDOW_STALL_TIMEOUT_MS`.
        let mut phase = RoomSyncPhase::new_after_login(0);
        let outcome = RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        };
        assert_eq!(
            phase.on_push_outcome(&outcome, 1_000),
            RoomNotification::None
        );

        // Nowhere near `DRAIN_WINDOW_STALL_TIMEOUT_MS` from window-open —
        // only reachable at all because `note_closer_failed` fired, and it
        // must flush right here rather than waiting for a tick.
        assert_eq!(
            phase.note_closer_failed(),
            Some(RoomNotification::Aggregate { count: 1 }),
            "closer-failure evidence over an already-nonempty backlog must force-close \
             immediately, without waiting for a scheduler tick or the full \
             DRAIN_WINDOW_STALL_TIMEOUT_MS to elapse from window-open"
        );
        assert!(
            !phase.is_draining(),
            "the immediate flush must leave the window closed"
        );
        assert_eq!(
            phase.on_scheduler_tick(1_100),
            None,
            "the window is already closed — a scheduler tick arriving after the immediate \
             flush must be a no-op, not a second flush"
        );
    }

    #[test]
    fn note_closer_failed_force_expires_the_stall_clock_for_the_next_post() {
        // This mission's own fix, pinned at the classifier level:
        // independent evidence the closer has failed must make the very
        // NEXT post force-close the window, without waiting out
        // `DRAIN_WINDOW_STALL_TIMEOUT_MS` from window-open.
        let mut phase = RoomSyncPhase::new_after_login(0);
        // Nowhere near the stall bound yet, and nothing absorbed yet either
        // (`drained_count == 0`) — nothing to flush immediately, so the call
        // itself must still leave the window open; only the next post
        // force-closes it. See `note_closer_failed_flushes_an_already_
        // absorbed_backlog_immediately` for the `drained_count > 0` case.
        assert_eq!(
            phase.note_closer_failed(),
            None,
            "nothing has been absorbed yet — nothing to announce immediately"
        );
        assert!(
            phase.is_draining(),
            "the call itself must not force-close anything when nothing is pending — only the \
             next post does"
        );

        let outcome = RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        };
        assert_eq!(
            phase.on_push_outcome(&outcome, 1_001),
            RoomNotification::Aggregate { count: 1 },
            "closer-failure evidence must force-close on the very next post, not require the \
             full DRAIN_WINDOW_STALL_TIMEOUT_MS to elapse from window-open"
        );
        assert!(!phase.is_draining());
    }

    #[test]
    fn note_closer_failed_is_a_no_op_once_the_window_is_already_closed() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert_eq!(
            phase.on_keep_alive_ack(0, 100),
            None,
            "nothing drained, nothing to announce"
        );
        assert!(!phase.is_draining());
        assert_eq!(
            phase.note_closer_failed(),
            None,
            "a window that is already closed has nothing to flush"
        );
        assert!(!phase.is_draining(), "must not reopen a closed window");
    }

    // ── Keep-alive cadence collapse (Lead A's real mechanism,
    // `meshcadet-room-inbound-still-dead-after-two-fixes`) ─────────────────

    #[test]
    fn keep_alive_stall_relogin_reopens_the_drain_window_for_polling_cadence() {
        // Reproduces the exact sequence both `f12cab1` and `b04e53b` HIL
        // captures show: two consecutive missed keep-alive round trips
        // invalidate the route and report the closer dead
        // (`RoomKeepAliveStall::on_tick` -> `note_closer_failed`), and the
        // very next scheduler tick — fired on every main-loop pass,
        // independent of the event above — force-closes the drain window.
        let mut phase = RoomSyncPhase::new_after_login(0);
        assert!(phase.is_draining());

        // Nothing absorbed yet in this reproduction, so `note_closer_failed`
        // itself reports nothing to flush (mirrors `firmware::main`'s
        // invalidation branch, which carries no post of its own).
        assert_eq!(phase.note_closer_failed(), None);

        // `firmware::main`'s `on_scheduler_tick` call runs BEFORE the
        // has_route()/reflood-vs-keep-alive branch, every single pass —
        // this is the very next one, a few ms later.
        assert_eq!(phase.on_scheduler_tick(1), None);
        assert!(
            !phase.is_draining(),
            "the window force-closes within one tick of the closer being confirmed dead — this \
             is the pre-existing, correct notification behaviour, not itself the bug"
        );

        // Without `note_relogin`, `is_draining()` stays `false` forever —
        // even though the relearn this same invalidation triggered succeeds
        // moments later — silently collapsing `firmware::main`'s keep-alive
        // cadence from the 15 s draining interval to the 5-minute routine
        // one for the rest of the device's uptime. The fix: a completed
        // login (boot OR relearn) must reopen the window.
        phase.note_relogin(2);
        assert!(
            phase.is_draining(),
            "a completed (re)login must reopen the drain window so the keep-alive scheduler \
             resumes polling at the tight cadence instead of the 5-minute one"
        );
    }

    #[test]
    fn keep_alive_cadence_survives_a_relogin_end_to_end() {
        // End-to-end with the actual scheduler cadence selector
        // (`room_keep_alive_interval_ms`) and firmware::main's real
        // constants, proving the user-visible consequence of the collapse
        // above: without the fix, the very next scheduler-interval lookup
        // after a relearn silently falls back to the 5-minute routine
        // cadence with zero evidence the session is caught up.
        const FIRST_DELAY_MS: u64 = 10_000;
        const DRAINING_INTERVAL_MS: u64 = 15_000;
        const ROUTINE_INTERVAL_MS: u64 = 300_000;

        let mut phase = RoomSyncPhase::new_after_login(0);
        phase.note_closer_failed();
        phase.on_scheduler_tick(1);
        assert!(
            !phase.is_draining(),
            "collapsed, mirroring the HIL captures"
        );

        let collapsed_interval = room_keep_alive_interval_ms(
            42_376, // a nonzero `last_keep_alive_ms` — not the first-ever tick
            phase.is_draining(),
            FIRST_DELAY_MS,
            DRAINING_INTERVAL_MS,
            ROUTINE_INTERVAL_MS,
        );
        assert_eq!(
            collapsed_interval, ROUTINE_INTERVAL_MS,
            "before the fix: a relearn in progress is polled on the 5-minute cadence"
        );

        // The fix: `apply_room_login_outcome` calls `note_relogin` the
        // moment the relearn's login reply lands.
        phase.note_relogin(43_326);
        let recovered_interval = room_keep_alive_interval_ms(
            42_376,
            phase.is_draining(),
            FIRST_DELAY_MS,
            DRAINING_INTERVAL_MS,
            ROUTINE_INTERVAL_MS,
        );
        assert_eq!(
            recovered_interval, DRAINING_INTERVAL_MS,
            "after the fix: a relearn's completed login restores the tight polling cadence"
        );
    }

    /// `meshcadet-room-post-still-no-notify-hil`'s own defect, pinned at the
    /// classifier level: a room's HIL capture sent exactly ONE post ("Test
    /// 6") while the drain window was open, then no further post ever
    /// arrived. That post was correctly folded in as `RoomNotification::None`
    /// (the closer's failure hadn't been detected yet) — but once the closer
    /// IS confirmed dead, deferring the flush to "the next post" (the prior
    /// mission's fix) swallows that post's notification forever, because
    /// there is no next post in this session. `note_closer_failed` must
    /// flush the already-absorbed backlog immediately, right at the moment
    /// the closer is confirmed dead — with no second post required at all.
    #[test]
    fn note_closer_failed_flushes_an_already_absorbed_backlog_immediately() {
        let mut phase = RoomSyncPhase::new_after_login(0);
        let outcome = RoomPushOutcome {
            ack_hash: [0; 4],
            post_ts: 0,
            entry: Some(HistoryEntry {
                sender_hash: 0,
                msg_type: HistoryMsgType::Dm,
                timestamp: 0,
                text: [0; MAX_HISTORY_TEXT_LEN],
                text_len: 0,
            }),
            author_pubkey_prefix: [0; 4],
        };
        // The one and only post of this session, folded silently in — the
        // closer's failure is still unknown at this point, exactly as in
        // the HIL capture.
        assert_eq!(
            phase.on_push_outcome(&outcome, 500),
            RoomNotification::None,
            "still draining, closer not yet known to have failed: silent, correct fold-in"
        );
        assert!(phase.is_draining());

        // The closer is now confirmed dead (main.rs's keep-alive-stall
        // invalidation branch) — and, critically, NO further post ever
        // arrives in this session to pick up the deferred flush.
        assert_eq!(
            phase.note_closer_failed(),
            Some(RoomNotification::Aggregate { count: 1 }),
            "a backlog already absorbed when the closer is confirmed dead must flush right here \
             — waiting for a next post that may never arrive would swallow this notification \
             forever, exactly as HIL observed for \"Test 6\""
        );
        assert!(
            !phase.is_draining(),
            "the immediate flush must also close the window, restoring live parity from here on"
        );

        // A no-op on a second call: nothing left to flush, and the window
        // must not reopen.
        assert_eq!(
            phase.note_closer_failed(),
            None,
            "the window is already closed and already flushed — nothing left to announce"
        );
    }

    // ── Full integration: 32-post login backlog through the real double ────

    #[test]
    fn full_32_post_drain_through_the_double_yields_one_aggregate_and_32_deduped_entries() {
        // This mission's first Acceptance bullet, end to end: a real login,
        // a real 32-post drip through `RoomServerDouble` (one push/ACK at a
        // time, exactly like on-air), `handle_room_push`'s content dedup
        // feeding a growing `history` Vec exactly as `main.rs`'s
        // `room.recent` would, AND `RoomSyncPhase` classifying every one of
        // them — not the synthetic-outcome unit tests above, the actual
        // wire pipeline.
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0xA0u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);

        for i in 0..32u32 {
            double.seed_post(
                &other_author.pubkey,
                2000 + i,
                format!("post {i}").as_bytes(),
            );
        }

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();
        let mut history: Vec<HistoryEntry> = Vec::new();
        let mut phase = RoomSyncPhase::new_after_login(0);

        loop {
            let mut wire = [0u8; 256];
            let Some(n) = double.push_next(&client.pubkey, &mut wire) else {
                break;
            };
            let outcome =
                handle_room_push(&shared, &wire[..n], &client.pubkey, conv_hash, &history)
                    .expect("push must decode");
            assert_eq!(
                phase.on_push_outcome(&outcome, 0),
                RoomNotification::None,
                "every post in the initial drain must be suppressed, not individually notified"
            );
            let entry = outcome.entry.expect("a fresh push must produce an entry");
            history.push(entry);
            assert!(double.handle_ack(&client.pubkey, &outcome.ack_hash));
        }

        assert_eq!(
            history.len(),
            32,
            "all 32 posts deduped into distinct entries"
        );

        // The drain window closes on the keep-alive ACK reporting 0 — this
        // mission's own liveness/backlog-depth probe.
        let mut ka_raw = [0u8; 64];
        let ka_n = encode_keep_alive(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            9000,
            0,
            &mut ka_raw,
        );
        let ka_ack = double
            .handle_keep_alive(&client.pubkey, &ka_raw[..ka_n])
            .expect("keep-alive must be accepted");
        let unsynced = decode_keep_alive_ack(&ka_ack).unwrap().unsynced_count;
        assert_eq!(unsynced, 0, "everything was drained: nothing left unsynced");
        assert_eq!(
            phase.on_keep_alive_ack(unsynced, 9_000),
            Some(RoomNotification::Aggregate { count: 32 }),
            "closing the drain window fires exactly ONE aggregate notification for all 32"
        );
    }

    // ── Full integration: this mission's own defect, through the double ────

    /// This mission's Acceptance bullet 1, end to end through the real wire
    /// pipeline, in the manner of
    /// `live_post_after_drain_through_the_double_is_never_filtered_by_room_hash`
    /// above: a room post arrives while the drain window is open and the
    /// keep-alive round-trip NEVER completes (the double never sees a
    /// `handle_keep_alive` call for this session at all — modelling the HIL
    /// capture's `out_path` that never gets learned, so no keep-alive is
    /// ever even sent) — the post must still fire the notification surface
    /// (badge + tone + blink) once `DRAIN_WINDOW_STALL_TIMEOUT_MS` elapses,
    /// not sit silently appended forever.
    #[test]
    fn post_after_stall_timeout_through_the_double_fires_the_notification_surface() {
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0xB0u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();
        let mut phase = RoomSyncPhase::new_after_login(0);
        let mut history: Vec<HistoryEntry> = Vec::new();

        #[allow(clippy::too_many_arguments)]
        fn push_and_classify(
            double: &mut RoomServerDouble,
            client: &Identity,
            author: &Identity,
            shared: &[u8; 32],
            conv_hash: u8,
            phase: &mut RoomSyncPhase,
            history: &mut Vec<HistoryEntry>,
            ts: u32,
            text: &[u8],
            now_ms: u64,
        ) -> RoomNotification {
            double.seed_post(&author.pubkey, ts, text);
            let mut wire = [0u8; 256];
            let n = double
                .push_next(&client.pubkey, &mut wire)
                .expect("the seeded post must be deliverable");
            let outcome = handle_room_push(shared, &wire[..n], &client.pubkey, conv_hash, history)
                .expect("push must decode");
            let notification = phase.on_push_outcome(&outcome, now_ms);
            history.push(outcome.entry.expect("a fresh push must produce an entry"));
            assert!(double.handle_ack(&client.pubkey, &outcome.ack_hash));
            notification
        }

        // First post: well inside the stall timeout, no keep-alive round-trip
        // has had a real chance to run yet — ordinary silent drain.
        assert_eq!(
            push_and_classify(
                &mut double,
                &client,
                &other_author,
                &shared,
                conv_hash,
                &mut phase,
                &mut history,
                2000,
                b"first, still draining",
                1_000,
            ),
            RoomNotification::None,
            "well within the stall timeout: still silently folded into the pending aggregate"
        );
        assert!(phase.is_draining());

        // No keep-alive is EVER exchanged over this session — `double` never
        // receives a `handle_keep_alive` call, exactly like a room whose
        // login round-trip never completes. A second post lands once the
        // full stall timeout has elapsed since window-open with zero
        // evidence of life in between.
        assert_eq!(
            push_and_classify(
                &mut double,
                &client,
                &other_author,
                &shared,
                conv_hash,
                &mut phase,
                &mut history,
                2001,
                b"second, stall timeout elapsed",
                DRAIN_WINDOW_STALL_TIMEOUT_MS,
            ),
            RoomNotification::Aggregate { count: 2 },
            "the round-trip that was supposed to close this window never completed — the stall \
             timeout must force it closed and fire the notification surface for the whole \
             backlog absorbed, not leave it silently appended with no badge/tone/blink forever"
        );
        assert!(!phase.is_draining());

        // Every post from here on is a genuinely live one, full parity with
        // the channel path — same as `RoomPostLive`'s contract.
        assert_eq!(
            push_and_classify(
                &mut double,
                &client,
                &other_author,
                &shared,
                conv_hash,
                &mut phase,
                &mut history,
                2002,
                b"third, now live",
                DRAIN_WINDOW_STALL_TIMEOUT_MS + 5_000,
            ),
            RoomNotification::Live,
            "after the forced close, every subsequent post must get full live parity"
        );
    }

    // ── Full integration: this mission's fix — closer-failure evidence ─────
    // short-circuits the blind stall bound ──────────────────────────────────

    /// `meshcadet-room-post-no-notification`'s own defect, reproduced end to
    /// end and proven fixed, THEN carried forward through
    /// `meshcadet-room-post-still-no-notify-hil`'s correction. HIL signature:
    /// a room whose flood-routed LOGIN keeps succeeding (repeated `login
    /// complete` logs on every relearn) while its route-direct KEEP-ALIVE
    /// never gets ACKed cycles through [`RoomKeepAliveStall`]'s
    /// `KEEP_ALIVE_STALL_THRESHOLD`-consecutive-miss invalidation over and
    /// over — and because `sync_phase` never once hears a keep-alive ACK,
    /// its `DRAIN_WINDOW_STALL_TIMEOUT_MS` clock has no idea anything is
    /// wrong. A post landing long before that 5-minute bound elapsed still
    /// got silently folded (`RoomNotification::None`) even with definitive,
    /// repeated proof in hand that the closer was never going to arrive.
    /// `note_closer_failed` (wired at the exact point `main.rs`'s scheduler
    /// detects the invalidation) now flushes that already-absorbed post
    /// immediately, right at invalidation time — not deferred to a next
    /// post, which is what a follow-on HIL capture caught still swallowing a
    /// lone "Test 6" post that had no successor. The relearn/resumed-
    /// keep-alive/second-post tail below then proves the window really did
    /// close: the second post gets full LIVE parity, not folded into a
    /// second aggregate.
    #[test]
    fn keep_alive_invalidation_short_circuits_the_blind_stall_bound() {
        let (client, server) = make_pair();
        let other_author = Identity::from_seed([0xC0u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);

        let outcome = login_direct(&mut double, &client, &server, b"guest-pw", 1000);
        let mut session = PersistedRoomSession::EMPTY;
        session.apply_login_outcome(&outcome);
        session.out_path[..2].copy_from_slice(&[0xAB, 0xCD]);
        session.out_path_len = 2;
        let mut stall = RoomKeepAliveStall::new();
        let mut phase = RoomSyncPhase::new_after_login(0);
        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();
        let mut history: Vec<HistoryEntry> = Vec::new();

        // A post arrives well before any keep-alive round-trip has had a
        // chance to run — ordinary, correct, silent drain.
        double.seed_post(&other_author.pubkey, 2000, b"first, still draining");
        let mut wire = [0u8; 256];
        let n = double
            .push_next(&client.pubkey, &mut wire)
            .expect("the seeded post must be deliverable");
        let outcome1 = handle_room_push(&shared, &wire[..n], &client.pubkey, conv_hash, &history)
            .expect("push must decode");
        assert_eq!(
            phase.on_push_outcome(&outcome1, 2_000),
            RoomNotification::None
        );
        history.push(outcome1.entry.expect("a fresh push must produce an entry"));
        assert!(double.handle_ack(&client.pubkey, &outcome1.ack_hash));
        session.record_synced_post_ts(outcome1.post_ts); // mirrors `handle_room_push_frame`'s watermark update

        // The route dies right after: every keep-alive from here on
        // vanishes — nothing reaches `double` at all, exactly what a dead
        // `out_path` means on the wire (mirrors `stall_then_relearn_
        // recovers_backlog_without_reboot`'s identical setup).
        for i in 1..KEEP_ALIVE_STALL_THRESHOLD {
            assert!(
                !stall.on_tick(true, &mut session),
                "miss {i}/{KEEP_ALIVE_STALL_THRESHOLD} must not yet invalidate out_path"
            );
        }
        assert!(
            stall.on_tick(true, &mut session),
            "the {KEEP_ALIVE_STALL_THRESHOLD}th consecutive miss must invalidate out_path"
        );
        assert_eq!(
            session.out_path_len, 0,
            "out_path must be zeroed on stall detection"
        );

        // `main.rs`'s exact call site: the moment invalidation fires, feed
        // it into the drain window too. A post is already sitting absorbed
        // (`drained_count == 1`) at this exact moment, so the flush must
        // fire right here — not deferred to a next post that, in the HIL
        // capture this correction targets, never arrived at all.
        assert_eq!(
            phase.note_closer_failed(),
            Some(RoomNotification::Aggregate { count: 1 }),
            "a backlog already absorbed when the closer is confirmed dead must flush \
             immediately, not wait on a next post that may never come"
        );
        assert!(
            !phase.is_draining(),
            "the immediate flush must also close the window"
        );

        // Login keeps succeeding on relearn (this defect's whole HIL
        // signature) even though the keep-alive that follows will fail
        // again, identically — the reflood backoff resets to its floor
        // every cycle because of exactly this.
        let relearn = login_direct(&mut double, &client, &server, b"guest-pw", 10_100);
        session.apply_login_outcome(&relearn);
        session.out_path[..3].copy_from_slice(&[0x11, 0x22, 0x33]);
        session.out_path_len = 3;
        stall.reset();

        // `stall_then_relearn_recovers_backlog_without_reboot`'s identical
        // correction: the double's simplified login helper regresses
        // `sync_since` to 0 on relogin, so the resumed keep-alive must carry
        // `force_since` to re-affirm the watermark BEFORE any push retry —
        // otherwise `push_next` below re-delivers the already-drained first
        // post instead of the genuinely new one, which is not what this
        // test exists to exercise.
        let mut raw = [0u8; 64];
        let ka_n = encode_keep_alive(
            &shared,
            server.pub_hash(),
            client.pub_hash(),
            10_150,
            session.sync_since,
            &mut raw,
        );
        let ka_ack = double
            .handle_keep_alive(&client.pubkey, &raw[..ka_n])
            .expect("the resumed keep-alive must be accepted");
        decode_keep_alive_ack(&ka_ack).expect("resumed keep-alive ACK must decode");

        // The window is already closed (flushed immediately above) — a
        // further post now gets full LIVE parity, exactly like the channel
        // path, proving the close genuinely took rather than merely
        // suppressing the notification.
        double.seed_post(&other_author.pubkey, 2001, b"second, after invalidation");
        let mut wire2 = [0u8; 256];
        let n2 = double
            .push_next(&client.pubkey, &mut wire2)
            .expect("the seeded post must be deliverable");
        let outcome2 = handle_room_push(&shared, &wire2[..n2], &client.pubkey, conv_hash, &history)
            .expect("push must decode");
        assert_eq!(
            phase.on_push_outcome(&outcome2, 10_200),
            RoomNotification::Live,
            "the window closed at invalidation time already fired its one aggregate for the \
             absorbed backlog — every post from here on gets full live parity, not a second \
             aggregate"
        );
        assert!(!phase.is_draining());
    }

    // ── Full integration: a genuinely live post is never hash-filtered ──────

    /// `meshcadet-room-notification-parity`'s Acceptance bullet 3: "add
    /// host-run coverage for the room-post notification path (event fires +
    /// is not filtered for a room `channel_hash`)". The synthetic-outcome
    /// unit tests above (`live_post_after_drain_closes_gets_full_parity`)
    /// already pin the classifier's behaviour against a hand-built
    /// `RoomPushOutcome`; this test drives the SAME claim through the real
    /// wire codec end to end (`RoomServerDouble` + `handle_room_push`,
    /// exactly like `full_32_post_drain_through_the_double_...` above does
    /// for the drain case) for a post that arrives genuinely live — after
    /// the drain window has already closed with nothing outstanding — and,
    /// critically, repeats the whole sequence against TWO independent room
    /// identities (so two different `channel_hash` values). If a per-hash
    /// filter ever crept into this path, one of these two hashes would fail
    /// to notify while the other succeeded; running both and asserting both
    /// `Live` is what actually rules that out, rather than merely asserting
    /// on one hash and hoping.
    fn assert_live_post_after_drain_closes_is_never_filtered(server_seed: u8) {
        let client = Identity::from_seed([0x11u8; 32]);
        let server = Identity::from_seed([server_seed; 32]);
        let other_author = Identity::from_seed([0xA0u8; 32]);
        let mut double = RoomServerDouble::new(server.clone(), b"admin-pw", b"guest-pw", false);
        login_direct(&mut double, &client, &server, b"guest-pw", 1000);

        let shared = client.ecdh_shared_secret(&server.pubkey);
        let conv_hash = server.pub_hash();
        let mut phase = RoomSyncPhase::new_after_login(0);

        // Close the drain window immediately: no backlog was seeded, so the
        // very first keep-alive reports unsynced_count == 0.
        let mut ka_raw = [0u8; 64];
        let ka_n = encode_keep_alive(&shared, conv_hash, client.pub_hash(), 1500, 0, &mut ka_raw);
        let ka_ack = double
            .handle_keep_alive(&client.pubkey, &ka_raw[..ka_n])
            .expect("keep-alive must be accepted");
        let unsynced = decode_keep_alive_ack(&ka_ack).unwrap().unsynced_count;
        assert_eq!(unsynced, 0, "nothing was ever seeded — no backlog to drain");
        assert_eq!(
            phase.on_keep_alive_ack(unsynced, 0),
            None,
            "closing an empty drain window announces nothing (count == 0)"
        );
        assert!(!phase.is_draining(), "drain window must now be closed");

        // NOW a genuinely new post arrives — after the window closed, same
        // as a real live message posted by another room member.
        double.seed_post(&other_author.pubkey, 2000, b"live hello");
        let mut wire = [0u8; 256];
        let n = double
            .push_next(&client.pubkey, &mut wire)
            .expect("the live post must be deliverable");
        let history: Vec<HistoryEntry> = Vec::new();
        let outcome = handle_room_push(&shared, &wire[..n], &client.pubkey, conv_hash, &history)
            .expect("push must decode");
        assert_eq!(
            phase.on_push_outcome(&outcome, 0),
            RoomNotification::Live,
            "channel_hash 0x{:02x} (server_seed 0x{server_seed:02x}): a live post after the \
             drain window closed must get full notification parity with a channel message, not \
             be silently suppressed",
            conv_hash,
        );
        assert!(double.handle_ack(&client.pubkey, &outcome.ack_hash));
    }

    #[test]
    fn live_post_after_drain_through_the_double_is_never_filtered_by_room_hash() {
        // Two distinct server identities → two distinct `channel_hash`
        // values (`Identity::pub_hash()` is derived from the pubkey). Both
        // must classify identically.
        assert_live_post_after_drain_closes_is_never_filtered(0x12);
        assert_live_post_after_drain_closes_is_never_filtered(0x99);
    }

    // ── `room_keep_alive_interval_ms` (F2 regression guard) ─────────────────
    //
    // Pins `meshcadet-room-session-state-to-ui`'s F2 fix: the scheduler must
    // never gate its FIRST post-login tick on the full routine cadence, and
    // must poll far more often than that routine cadence while
    // `RoomSyncPhase::is_draining()` is still true.

    #[test]
    fn first_tick_always_uses_the_short_first_delay_regardless_of_drain_state() {
        // `last_keep_alive_ms == 0` is the "never ticked yet" sentinel — the
        // short delay applies whether or not `is_draining` happens to be
        // true, since a fresh `RoomSyncPhase::new_after_login()` always is.
        assert_eq!(
            room_keep_alive_interval_ms(0, true, 10_000, 15_000, 300_000),
            10_000,
        );
        assert_eq!(
            room_keep_alive_interval_ms(0, false, 10_000, 15_000, 300_000),
            10_000,
        );
    }

    #[test]
    fn draining_session_uses_the_tight_cadence_not_the_routine_one() {
        // Regression guard for the exact F2 defect: with the old single-gate
        // scheduler, a still-draining session waited the FULL routine
        // interval (300_000 ms) between ticks — up to 5 minutes before the
        // drain window's only closer (a keep-alive ACK) could even be sent
        // again, no matter how quickly the underlying backlog itself
        // finished pushing. `last_keep_alive_ms` nonzero here models "a
        // keep-alive has already fired once" (the first-tick branch above
        // no longer applies).
        assert_eq!(
            room_keep_alive_interval_ms(12_345, true, 10_000, 15_000, 300_000),
            15_000,
            "a still-draining session must poll on the tight cadence, not the 5-minute one"
        );
    }

    #[test]
    fn drained_session_reverts_to_the_routine_cadence() {
        assert_eq!(
            room_keep_alive_interval_ms(12_345, false, 10_000, 15_000, 300_000),
            300_000,
        );
    }

    // ── `room_reflood_interval_ms` (FINDING B regression guard) ─────────────
    //
    // Pins `meshcadet-room-reflood-login-backoff`'s fix: the re-flood-login
    // branch's cadence must be computable WITHOUT any of
    // `room_keep_alive_interval_ms`'s inputs (`is_draining`,
    // `draining_interval_ms`) — the whole point is that it can no longer be
    // silently re-coupled to that gate.

    #[test]
    fn reflood_first_attempt_uses_the_initial_backoff() {
        assert_eq!(room_reflood_interval_ms(0, 30_000, 300_000), 30_000);
    }

    #[test]
    fn reflood_backoff_doubles_each_consecutive_attempt() {
        assert_eq!(room_reflood_interval_ms(1, 30_000, 300_000), 60_000);
        assert_eq!(room_reflood_interval_ms(2, 30_000, 300_000), 120_000);
        assert_eq!(room_reflood_interval_ms(3, 30_000, 300_000), 240_000);
    }

    #[test]
    fn reflood_backoff_caps_at_the_ceiling_and_never_regresses_below_it() {
        // Regression guard for the exact FINDING B defect: an offline room
        // server must never again be re-flooded on an unbounded, un-capped
        // cadence — every attempt from here on must land at exactly the
        // ceiling, never above it.
        for attempts in 4..40 {
            assert_eq!(
                room_reflood_interval_ms(attempts, 30_000, 300_000),
                300_000,
                "attempt {attempts} must be capped at the ceiling, not left to grow unbounded"
            );
        }
    }

    #[test]
    fn reflood_backoff_ceiling_is_never_below_the_routine_keep_alive_cadence() {
        // FINDING B's fix direction: "a ceiling at or above the routine
        // 300s" — a permanently-dead room server must never be re-flooded
        // MORE often than a routine keep-alive would have polled anyway.
        let routine_interval_ms = 300_000;
        for attempts in 0..20 {
            assert!(
                room_reflood_interval_ms(attempts, 30_000, routine_interval_ms)
                    <= routine_interval_ms,
            );
        }
    }
}
