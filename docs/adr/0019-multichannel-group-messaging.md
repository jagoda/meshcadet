# ADR-0019 — Multi-Channel Group Messaging: Every Provisioned Channel Transmits and Decrypts, `primary` Becomes the Default Channel

- **Status:** Proposed (2026-11-29)
- **Deciders:** Maintainer design review
- **Supersedes:** — (this ADR retires a *de-facto* single-channel model that no
  ADR ever decided; see §Context "Not a design, a bug against intent"). It
  **amends one sentence** of ADR-0002 §7 (the `primary` flag is a default,
  not a gate); ADR-0002's wire layout, uniqueness rule and every frame are
  unchanged.
- **Depends on:** ADR-0001 §1 (byte-exact MeshCore GRP_TXT interop: 1-byte
  channel hash, AES-128-ECB + 2-byte truncated HMAC-SHA256), ADR-0001 §2
  ("no public channels"), ADR-0002 (provisioning wire format; the
  `primary` flag and its single-primary invariant), ADR-0005
  (`firmware-core` extraction — the pattern the host-testable core here
  follows), ADR-0012 (dispatcher on core 0 / UI on core 1 — why RX crypto
  cost cannot stall the UI), ADR-0018 §D3 (the T-Deck pixel-identity gate)
- **Consumes (do not re-derive):** `firmware-core/src/config_store.rs`
  (`Channel`, `upsert_channel`, `resolve_channel_secret`),
  `protocol/src/crypto.rs` (MAC-then-decrypt op order),
  `firmware-core/src/dispatcher.rs` (`DuplicateFilter`),
  `firmware/src/main.rs`'s RX/TX GRP_TXT call sites, and this ADR's own
  §Findings — every fact below is cited to a line, nothing is re-measured
  from the device.
- **Code:** None. This ADR is docs-only: no firmware, `firmware-core`,
  `protocol`, `host`, `site`, golden-baseline, layout or `sdkconfig` change
  accompanies it. Each stage in §Staged plan lands as its own change.

## Context

### The owner decision this ADR implements

> "Yes. Multi-channel support is the intended behavior. All configured
> channels should support TX and RX."

### What the code does today

Exactly one channel is on air per boot:

1. At boot, `ProvisionedConfig::resolve_channel_secret`
   (`firmware-core/src/config_store.rs:492`) picks **one** channel — the
   `primary` one, else the first provisioned — and returns
   `Option<([u8; 32], usize)>` (secret bytes + key length).
2. `firmware/src/main.rs:1736` stores that in `channel_secret_owned`, then
   `:1739` narrows it to `Option<&[u8]>` and threads that single slice
   through the whole radio loop.
3. **TX** (`main.rs:3747-3760`): the UI's selected `channel_hash` is compared
   against `channel_hash_var(<that one secret>)`; a mismatch is
   `log::warn!`'d and **silently dropped** — no frame, no error surface, no
   history row.
4. **RX** (`main.rs:6005`): an inbound GRP_TXT whose `payload[0]` does not
   equal that one channel's hash is dropped before any crypto; if the hash
   matches but the key does not, `decode_grp_txt_var` fails its MAC and the
   packet is dropped.

### The owner decisions this ADR is authoritative for

Two further owner decisions fix the semantics this ADR must record — they
are binding, not options:

> 1. **`primary` is repurposed as the "default channel"** — kept, not
>    removed and not left as a fiction: the stored byte and the
>    `RSP_CHANNEL` field stay (no config migration, no protocol change); the
>    *meaning* becomes "the channel compose opens on", presented as
>    **Default channel** in the UI, CLI and docs, with the legacy field name
>    noted wherever it appears; the single-default invariant stays (exactly
>    one default whenever ≥1 channel exists); marking a channel default no
>    longer has any on-air effect, so demotion is a harmless preference
>    change.
> 2. **Unread indication needs no new design** — in the owner's words,
>    *"We already have unread badge support. For example, you can receive on
>    a room while looking at a channel. I don't expect a change here with
>    multi-channel."*

### Not a design, a bug against intent

Nothing in `protocol/`, `firmware-core/` or ADR-0002 is single-channel. The
provisioning wire format carries a *list* (`MAX_CHANNELS = 8`,
`firmware-core/src/config_store.rs:130`; `MAX_STAGING_CHANNELS = 8`,
`protocol/src/staging.rs:34`), `upsert_channel` appends freely
(`config_store.rs:523`), `list-channels` streams every entry
(`firmware/src/admin_server.rs:582-601`, `host/src/main.rs:830-849`), the web
provisioner renders all of them with a `Primary` column
(`site/provisioner.js:919-934`), and the T-Deck's Groups tab lists every one
as a tappable conversation with a full compose box behind it
(`firmware/src/main.rs:1585-1610`, `firmware/src/ui/mod.rs:3952`).

The device therefore *offers* N conversations and silently discards
everything addressed to N−1 of them. A silent drop is the worst of the
possible failure modes: the user sees a sent bubble in the thread, the
message never reaches the wire, and nothing anywhere says why.

This ADR replaces the singular secret with a boot-time channel *set*: any
provisioned channel transmits, and any provisioned channel is decrypted.

## Findings

### F1 — Blast radius: every use of the singular channel secret

Legend: **gate** = the code that makes the model single-channel;
**consumer** = code that only reads the resolved secret and needs no
behavioural change once the type changes; **surface** = read-back/display
that already handles a list.

| # | Site | Role | Disposition |
|---|---|---|---|
| 1 | `firmware-core/src/config_store.rs:468` `primary_channel()` | selects the one on-air channel | **keep**, repurposed as the default channel (§D3), plus promotion-on-upsert and a `default_channel()` wrapper |
| 2 | `firmware-core/src/config_store.rs:492` `resolve_channel_secret() -> Option<([u8;32], usize)>` | **the gate**: boot-time single-secret choice | **replaced** by `ChannelSet` (§D1) |
| 3 | `firmware/src/main.rs:1712-1713` (HIL arm) | hardcodes a one-entry secret | **consumer**: builds a one-entry set from `HIL_CHANNEL_SECRET` |
| 4 | `firmware/src/main.rs:1736-1737` (production arm) | `Option<([u8;32], usize)>` = the only `Option<[u8; N]>` plumbing in the tree | **replaced** by `ChannelSet::from_config` |
| 5 | `firmware/src/main.rs:1739-1740` `Option<&[u8]>` | the singular slice threaded through the loop | **replaced** by `&ChannelSet` |
| 6 | `firmware/src/main.rs:1746-1751` no-channel `log::warn!` | zero-channel diagnosability | **keep** (now `set.is_empty()`) |
| 7 | `firmware/src/main.rs:1774-1783` boot `channel hash=0x..` log | one line, one hash | **rewrite**: enumerate on-air channels (§D6) |
| 8 | `firmware/src/main.rs:3741-3746` `SendGroupMsg` no-channel arm | drops every group send | **keep** (empty set) |
| 9 | `firmware/src/main.rs:3747-3760` `SendGroupMsg` compare-and-drop | **the TX gate** | **replaced**: resolve hash → key, else refuse loudly (§D2) |
| 10 | `firmware/src/main.rs:3771` `channel_secret` argument | TX build call | **consumer**: passes the resolved `ChannelKey` |
| 11 | `firmware/src/main.rs:4353-4378` `build_ui_grp_txt(…, channel_secret: &[u8], …)` | encoder | **consumer**: signature takes `&ChannelKey` so "unresolved" is unrepresentable |
| 12 | `firmware/src/main.rs:4549` `on_receive(…, channel_secret: Option<&[u8]>, …)` | RX signature | **replaced** by `&ChannelSet` |
| 13 | `firmware/src/main.rs:4690` `PayloadType::GrpTxt` arm | dispatch | **consumer** |
| 14 | `firmware/src/main.rs:5986-6013` `handle_grp_txt` | **the RX gate**: hash compare at `:6005`, decrypt at `:6010` | **replaced**: fan-out over the set (§D1) |
| 15 | `firmware/src/main.rs:1590-1592` Groups-list snapshot | hashes every channel for the UI catalog with `(key_len as usize).min(secret.len())` — *not* `key_len_resolved()` | **consumer**, with the clamp divergence folded into Stage A (X-3) |
| 16 | `firmware/src/admin_server.rs:596` `RSP_CHANNEL` hash | read-back, already per-channel | **surface** — no change |
| 17 | `firmware/src/provisioning_server.rs:420` `RSP_CHANNEL` hash | read-back, already per-channel | **surface** — no change |
| 18 | `protocol/src/codec.rs:276/286` `channel_hash(_var)` | hash = `SHA256(secret[..key_len])[0]` | **no change** (wire format) |
| 19 | `protocol/src/codec.rs:314-330` `encode_grp_txt_var`, `:423-438` `decode_grp_txt_var` | already take `&[u8]` secret | **no change** |
| 20 | `protocol/src/crypto.rs:146/178` `encrypt_then_mac_var` / `mac_then_decrypt_var` | already take `&[u8]` hmac key | **no change** |
| 21 | `firmware-core/src/dispatcher.rs:77/84` + `firmware/src/main.rs:3335` | dedup gate, upstream of decode | **no change** (see F4) |
| 22 | `firmware/src/ui/mod.rs:3952` `SendGroupMsg { channel_hash, … }` | UI already carries a per-conversation hash | **no change** — the UI is already multi-channel |
| 23 | `host/src/main.rs:830-849` `list-channels`, `:888-929` add/del | already list/add/remove freely | **no change** (§D7) |
| 24 | `site/provisioner.js:919-934` channel table; `site/provisioner/codec.js:404-413` | already a list | **no change** except the two tooling defects (§D9) |

The blast radius is therefore **three functions and one boot local**: the
config-store resolver, the two `main.rs` call sites, and the `Option<&[u8]>`
thread. Everything else already speaks "a channel", not "the channel".

Note that no `Option<[u8; N]>` exists anywhere in `protocol/`,
`firmware-core/` (beyond the return value in row 2) or `host/`: channel
secrets are `&[u8; 32]`/`&[u8]` at the wire boundary and `[u8; 32] + key_len`
in persistence. The singular model is *entirely* a boot-time narrowing in
`firmware/src/main.rs`.

### F2 — Group RX end to end, and what N-channel fan-out actually costs

**The path, today.** An inbound frame is parsed by
`firmware_core::rx_frame::parse_rx_frame_header`, hashed by
`DuplicateFilter::is_duplicate` (`main.rs:3335`), and only if new reaches
`on_receive` (`main.rs:3374`) → the `GrpTxt` arm (`:4690`) → `handle_grp_txt`
(`:5995`), which (a) rejects when no channel is provisioned (`:5996`),
(b) compares `payload[0]` to `channel_hash_var(secret)` (`:6005`),
(c) calls `decode_grp_txt_var` (`:6010`) = `mac_then_decrypt_var` =
**HMAC-SHA256-2 verify first, AES-128-ECB decrypt second**
(`protocol/src/crypto.rs:178-200`).

**Crypto operations per inbound GRP_TXT, exactly** (payload = 1-byte hash +
2-byte MAC + N×16 bytes ciphertext):

| Step | Today | After, 1 hash match | After, 8 hash matches |
|---|---|---|---|
| `packet_dedup_key` SHA-256 (`[ptype]‖payload`) | 1 | 1 | 1 |
| channel-hash SHA-256 (`channel_hash_var`) | **1** (2 on the mismatch log path, `:6005` + `:6006`) | **0** (cached at boot) | 0 |
| 1-byte hash comparisons | 1 | ≤ 8 | 8 |
| HMAC-SHA256-2 verifications | 1 | 1 | 8 |
| AES-128-ECB block decrypts | N | N | N (only the MAC-passing key) |

With a 64-byte ciphertext (a ~70-byte group text), one HMAC-SHA256-2 is
**5 SHA-256 compressions** (inner key block + 2 message blocks + outer key
block + 1 digest block) and AES is 4 blocks. Totals: **8 compressions today**,
**7 after** in the common case, **42 after** in the pathological case.

**How many secrets actually match the hash?**

- A packet addressed to one of our channels: exactly **1** entry matches,
  unless another entry's 1-byte hash collides with it —
  `1 − (255/256)^7 = 2.70%`.
- A packet addressed to a channel we do not have: **0** matches with
  probability 96.9%, so the frame costs **zero** crypto (8 byte compares)
  — identical to today's mismatch short-circuit.
- Expected HMACs per addressed packet: `1 + 7/256 = 1.027`.

So the per-packet crypto cost in the common case is **not merely unchanged,
it is one SHA-256 cheaper than today**, because the table precomputes each
channel's hash once at boot instead of recomputing it per packet.

**Cycles / microseconds.** The packet path uses `sha2`/`hmac`/`aes` from
`protocol/Cargo.toml:14-18`, all with `default-features = false`. On
`xtensa-esp32s3-espidf` those resolve to the **portable RustCrypto `soft`
backends** — `sha2`'s `asm` feature is x86/AArch64-only and `aes`'s
AES-NI/NEON backends are target-feature-gated. **The ESP32-S3's SHA and AES
hardware accelerators are not in this path at all**; they are reachable only
through ESP-IDF's mbedTLS, which `protocol/` does not use. At 240 MHz
(`firmware/sdkconfig.defaults:102`), a portable SHA-256 compression costs
~20–60 cycles/byte = 1,280–3,840 cycles = **5.3–16 µs** (the published range
for portable SHA-256 on comparable 32-bit MCUs; the exact figure is
unmeasured on this target — the repo says so itself in
`perf_loop_model/src/params.rs:153-161`).

| Case | SHA-256 compressions | Estimated cost @240 MHz |
|---|---|---|
| Today, 1 channel | 8 | 42–128 µs |
| Multi-channel, 1 hash match (common) | 7 | 37–112 µs |
| Multi-channel, 8 hash matches (pathological) | 42 | **225–672 µs** |

**Worst case — all 8 sharing a hash byte.** The extra work is 7 HMACs
(≈ 190–560 µs). For scale: one CAD window is `CAD_ACTIVE_MS = 8.192`
ms (exact analytical value, `perf_loop_model/src/sim.rs`), one RX poll
yields for `RX_POLL_YIELD_MS = 20` ms (`firmware/src/main.rs:2298`), and a
19-byte LoRa frame at SF7/125 kHz occupies the air for ~40-50 ms. The
pathological case is therefore **2.7–8.2% of one CAD window, and ~1/70th of
the airtime the attacker must spend to trigger it once.**

**Is that a denial-of-service concern?** No, and the reason is structural
rather than a matter of degree:

1. `payload[0]` is cleartext and attacker-chosen, so hitting a known channel
   hash is trivial (our own transmissions broadcast it). But the *cost of
   the worst case is a property of our own key set*, not of the packet: a
   remote sender cannot create the 8-way collision, only exploit a device
   whose operator provisioned one.
2. Per trigger the attacker spends ~45 ms of shared airtime to cost us
   ≤0.7 ms of core-0 CPU — they lose by ~70×, and the frame itself is
   deduplicated (`main.rs:3335`), so repeats of the same frame cost nothing.
3. The fan-out runs on core 0 in the dispatcher loop; the UI is on core 1
   (ADR-0012 §D3), so even 0.7 ms cannot stall a repaint or a keystroke.
4. Zero extra work is reachable from *arbitrary* noise: a wrong hash byte
   short-circuits after 8 byte compares, exactly today's behaviour. That is
   the property that would have made an unfiltered "try all 8 keys" design a
   real DoS; the pre-filter is what removes it.

It is a **slower packet** in the pathological case, and a *faster* one in
every other. The mitigation that matters is not a runtime cap (which would
silently break the legitimate 8-channel case) but a boot-time warning when
two provisioned channels share a hash byte (§D9 defect X-4, a boot-time
warning).

### F3 — The wire format does not change

Multi-channel is a **local key-selection** change. Nothing on air moves:

- same frame, same header (`GRP_TXT` = 0x05, flood `0x15`), same
  `1-byte channel hash ‖ 2-byte MAC ‖ ciphertext` payload layout
  (`protocol/src/codec.rs:25-30, 314-330`);
- same `channel_hash = SHA256(secret[..key_len])[0]` (`codec.rs:276-287`);
- same encrypt-then-MAC / MAC-then-decrypt (`crypto.rs:146,178`);
- `encode_grp_txt_var`/`decode_grp_txt_var` signatures are already
  `&[u8]`-secret and do not change, so the goldens
  (`protocol/tests/fixtures/wire/companion_v1_18_0.json` `grp_txt_v118`) and
  `protocol/tests/tx_frame_wire.rs` stay byte-identical.

**Interop.** A multi-channel device's frames for a given secret are
byte-identical to a single-channel device's, because the *encoder* only ever
sees one resolved key. A single-channel device is exactly the 8-entry table
with 1 entry: it decrypts the multi-channel device's frames on the shared
channel, ignores the rest, and vice versa. Upstream MeshCore companions keep
a channel list of their own (`GroupChannel`), resolve an inbound GRP_TXT by
its 1-byte hash against that list, and MAC-verify under the resolved secret —
the same shape as this design, which is why the change is a fix toward
upstream, not a divergence from it. (Upstream is cited as specification, not
vendored — repo NOTICE policy.)

**What a mismatched-key packet looks like, on each side:**

| Where | Mismatch | What happens |
|---|---|---|
| MeshCadet RX | hash byte matches no provisioned channel | dropped before any crypto; `rx_diag!` (`main.rs:6006`) = `log::debug!` in release → **silently ignored** |
| MeshCadet RX | hash byte matches, key differs | MAC fails → `log::warn!("RX GRP_TXT: decode error: MacMismatch")` (`main.rs:6050`); no UI event, no history row → **ignored, logged once** |
| MeshCadet TX (after §D2) | hash byte resolves to no channel | refused loudly to the user (§D2) — **no longer possible to be silent** |
| MeshCore companion RX | no channel matches the hash | dropped, no display, no ACK → **silently ignored** |
| any sender, either side | key mismatch | GRP_TXT has **no per-recipient wire ACK at all**, so the sender learns nothing except the absence of a heard repeat — which is exactly the signal `PendingChannelAck` (`main.rs:361-400`) already uses for delivery |

Confirmed silent, in both directions, and by wire-format construction rather
than by our choice: a broadcast channel message has no delivery feedback to
give.

### F4 — Deduplication, repeats, and first-match-wins

- **Dedup runs before the payload dispatcher.** `main.rs:3335` drops a
  repeated frame and `:3370` inserts a new one *before* `on_receive` is
  called. The channel fan-out is *inside* one `handle_grp_txt` call, so one
  frame can produce at most one displayable message. Fan-out **cannot**
  double-deliver.
- **Two channels with the same secret cannot exist.** `upsert_channel` keys
  on the full 32-byte `secret` (`config_store.rs:523-551`), so re-adding a
  known key renames in place. (Corollary worth knowing: a 128-bit key
  `X‖0¹⁶` and a 256-bit key `X‖0¹⁶` are the *same* entry — identity is the
  32-byte buffer, not `(secret, key_len)`.)
- **Two channels with the same 1-byte hash can exist.** The hash is
  `SHA256(secret)[0]`; distinct secrets collide with p = 1/256 per pair.
  Consequences: RX tries both candidates; TX resolves to the lowest index
  (deterministic); the Groups tab shows two rows that open the same
  conversation thread (already true today, since `messages`/`unread` are
  keyed by hash — see defect X-4).
- **A packet that authenticates under two keys.** Possible only by accident:
  a wrong key's MAC passes the 2-byte truncated check with p = 2⁻¹⁶, and
  only for a candidate whose hash byte already matched. **First match wins**
  (index order), and that is safe because:
  1. the conversation key is `payload[0]`, which is *identical* for every
     candidate, so a false accept cannot mis-file a message into the wrong
     thread;
  2. a 2⁻¹⁶ false-accept budget per key is the wire format's own (2-byte
     MAC, ADR-0001 §1) — multi-channel adds no new weakness, it only adds up
     to 8 independent 2⁻¹⁶ chances inside one already-matching thread;
  3. the decrypted plaintext under a wrong key is AES noise, and
     `decode_txt_msg_plaintext` (`codec.rs:220-232`) cannot reject it (it
     validates length only), so the visible outcome would be one garbled
     bubble — not a forged message under an attacker's control, and not a
     delivery to a channel the packet was not addressed to.
  Trying every candidate and preferring "the one that decodes as valid
  UTF-8" was rejected: it doubles the AES work on every genuine packet to
  defend against a 1-in-65,536 event that is already inside the format's
  budget.

### F5 — What the UI can even select (and why §D2's error path is defensive)

The Groups list is built solely from `self.channel_items`, seeded once at
boot from the same `ProvisionedConfig` the dispatcher snapshots
(`main.rs:1585-1610` → `UiEvent::BootSeed` → `ui.set_channels`,
`firmware/src/ui/mod.rs:1892`). `build_channel_items` iterates that catalog
and nothing else (`firmware-core/src/ui/contact_list.rs:120-146`), and
history hydration (`seed_conversation`, `ui/mod.rs:1925`) fills `messages`
only — it never adds a catalog row. Host-side `add-channel`/`del-channel`
mutate NVS but not either in-memory snapshot (`admin_server.rs:68-72`).

Therefore **the UI can only ever select a hash that is in the boot catalog**,
and that catalog is exactly the dispatcher's key set. Two consequences:

1. §D2's "unknown hash" branch is a *defensive* invariant, not a state a
   user can reach today. Its value is that it makes "never silently drop" a
   property of the code rather than of the current equivalence between two
   snapshots.
2. The user-visible bug is entirely in the *resolvable* path: a hash the
   device can resolve but refuses to transmit on, because it is not the one
   primary secret. That is what §D2 fixes.

### F6 — The unread-badge machinery already handles channel-vs-channel

The owner's example ("you can receive on a room while looking at a
channel") is served by one path, and that path is per-hash, not
per-channel-count:

| Piece | Site | What it keys on |
|---|---|---|
| unread counter | `UiRuntime.unread: HashMap<u8, u32>` — `firmware/src/ui/mod.rs:974` | conversation hash |
| unread gate | `incoming_message_is_unread(active_convo, hash, is_channel)` — `firmware-core/src/ui/message_view.rs:46-52` (pure, host-tested) | the `(hash, is_channel)` pair currently open |
| channel receive | `UiEvent::IncomingGroupMsg` arm — `ui/mod.rs:3421-3464` | `channel_hash` **taken straight off the wire** (`main.rs:6033`) |
| room receive | `UiEvent::RoomPostLive` — `ui/mod.rs:3484-3505` ("Full parity with IncomingGroupMsg") and `RoomDrainComplete` — `ui/mod.rs:3506-3522` (`+= count` aggregate) | the room's hash |
| badge render | `build_channel_items(&channel_items, &messages, &unread)` — `firmware-core/src/ui/contact_list.rs:120-145`; `format_unread_badge` — `:33-39` (the `9+` clamp) | iterates the catalog, reads the two maps |

The load-bearing property: the `IncomingGroupMsg` arm increments
`unread[channel_hash]` and then **re-pushes the whole Groups model** into an
already-open `ContactList` (`screen.set_channels(&build_channel_items(…))`,
`ui/mod.rs:3457-3461`) — so a message on channel B badges B's row while the
user is reading channel A, exactly as a room post badges a room row while
the user is reading a channel. That mechanism was *missing* historically and
was added precisely because "`self.unread` was incremented but nothing ever
pushed the updated count into the Slint model" (that comment is still at
`ui/mod.rs:3453-3456`).

**Does anything assume "only one channel can receive"?** No, and this is
checkable rather than asserted: every piece above keys on the hash (or on
the `(hash, is_channel)` pair), and the fan-out (§D1) does not change the
byte the UI receives — `payload[0]` is the same conversation key before and
after. The two singular things in the RX/TX path are singular for unrelated
reasons:

- `channel_items` is a boot catalog, and it contains exactly the same set of
  hashes the dispatcher can decrypt (§F5) — the requirement is "one row per
  provisioned channel", which already holds for 8.
- `PendingChannelAck` (`main.rs:361-400`) is a single slot keyed on **our
own outbound frame's** dedup key, not on an inbound channel — unaffected by
  which channel a received packet belongs to.

So multi-channel reuses the badge machinery **unchanged**, and §D5 records
that. (One residual, already listed as defect X-4: two provisioned channels
that share a hash byte share one row and one badge, because the badge is
keyed by hash. That is a property of the 1-byte hash, not of the badge code.)

### F7 — Where a "last used channel" could live

Three candidate surfaces were checked before recommending anything:

| Surface | What it is | Fit |
|---|---|---|
| `UiRuntime` fields — `active_convo`, `contact_list_selected`, `pending_compose_seed`, `channel_items` (`ui/mod.rs:960-1010`) | RAM-only, per-boot UI state; the UI thread lives for the whole boot | **exact precedent**: "where the user was" is already RAM-only |
| `mc_rts` blob — `firmware-core/src/runtime_settings_store.rs` | versioned NVS blob, namespace `mc_rts`, sole writer = UI thread, version `0x02` | adding a byte is precedented **without** a version bump (`backlight_brightness`, `:65-80`, appended additively within `0x02`) |
| `ProvisionedConfig` (`config_store.rs`, blob versions `v0x02`/`v0x03`) | the admin_server thread's source of truth, owned by a *different thread* | **wrong by construction**: a UI-thread convenience must not create a second writer of the config blob (`runtime_settings_store.rs:15-36` exists to prevent exactly that) |

So the premise in the brief — that persisting this would cost a
`CFG_VERSION` bump and a migration — is **not** the binding cost.
`ProvisionedConfig` is the wrong home for a different reason (two writers),
while the *natural* home (`mc_rts`) is additive within its current version.
The real cost of persisting is therefore: one more field in a versioned
blob, a save on every compose-open (a flash write for a navigation
convenience), and a new defensive case for a stale persisted value. §D4
recommends volatile anyway, on those grounds rather than on a migration
that does not exist.

## Decision

### D1 — One boot-time `ChannelSet`; RX fans out over it

A new pure module, `firmware_core::channel_set`, owns the whole decision:

```rust
pub struct ChannelKey { pub hash: u8, secret: [u8; 32], key_len: u8 }
pub struct ChannelSet { entries: [ChannelKey; MAX_CHANNELS], len: u8 }
```

- `ChannelSet::from_config(&ProvisionedConfig) -> Self` — one
  `channel_hash_var` per entry, **once per boot**, honouring
  `Channel::key_len_resolved()` (never a raw cast).
- `ChannelSet::from_single(secret, key_len)` — the `hil` arm's one-entry set.
- `is_empty()`, `len()`, `default_hash() -> Option<u8>` (the default channel's
  hash, §D3).
- `secret_for_hash(hash) -> Option<&ChannelKey>` — TX resolution, lowest
  index wins (deterministic under a hash collision).
- `try_decrypt(payload, pt_buf) -> Option<(u8 /*hash*/, GrpTxtFields)>` —
  the RX fan-out: scan the cached hash bytes, and for each candidate call
  `decode_grp_txt_var`, returning on the **first** success. Zero candidates
  → `None` with no crypto performed.

Fixed-size, no heap, 8 × 34 = 272 bytes. `handle_grp_txt` keeps its
side-effects (log line, `append_history`, `UiEvent::IncomingGroupMsg`) and
delegates the decision to this module, which is host-testable under
`cargo test --workspace` per ADR-0005 — the firmware crate's own
`#[cfg(test)]` blocks type-check but never run on host
(`firmware/src/ui/mod.rs:5772`).

RX behaviour is otherwise unchanged: receiving is never region-gated
(ADR-0015 D1), history and UI-event parity are preserved, and a packet for
an unprovisioned channel remains ignorable at zero cost.

### D2 — TX resolves the selected hash; an unknown hash is refused, never dropped

`UiCommand::SendGroupMsg { channel_hash, .. }` resolves through the **same**
`ChannelSet` the RX path uses:

- resolved → `build_ui_grp_txt` takes the resolved `&ChannelKey` (not a bare
  `&[u8]`), so an unresolved secret is **unrepresentable at the call site**
  — the same "make the bad state unrepresentable" discipline as
  `RegionScope` (ADR-0015 D4). The frame, the `PendingChannelAck` record,
  the history row and the log line are unchanged.
- unresolved → `UiEvent::GroupSendRefused { channel_hash, reason }`, handled
  exactly like `RoomPostRefused` (`ui/mod.rs:3571-3600`): a
  `"System: <reason>"` record appended to that conversation's thread, no
  unread bump, no notification. **No markup change** — a message body, not
  chrome (see §D8).
- empty set → today's early `log::warn!` arm is kept verbatim; no channel is
  provisioned, so nothing can resolve.

Why the thread bubble rather than a read-only compose banner: see §D8 and
§Release framing.

### D3 — `primary` is repurposed as the **default channel**

**Decision: the stored byte survives, the wire field survives, the invariant
is retained and *strengthened*, and the meaning changes from "the channel
that is on air" to "the channel compose opens on".** It keeps its legacy
name in the code, the NVS blob and the wire (`primary`, `ADD_CHANNEL`'s
`primary` byte, `RSP_CHANNEL.primary`, `--primary`), and is presented as
**Default channel** everywhere a human reads it. No config migration, no
`CFG_VERSION` bump, no protocol change, no field rename on the wire.

- **Why repurpose rather than remove:** the flag is on the wire (ADR-0002
  §ADD_CHANNEL) and in NVS. Removing it is a protocol change this ADR rules
  out; leaving it with no meaning at all is the "fiction" the owner
  explicitly rejected. Repurposing costs nothing and makes "which channel
  should I start on?" answerable by every tool that already reads the
  read-back.
- **Why repurpose rather than keep as a gate:** the gate is the bug (§F1
  rows 2, 9, 14). §D1/§D2 remove it; what is left of the flag is a
  preference, and a preference is exactly what a default is.
- **On-air effect: none, by construction.** Nothing in the TX or RX path
  consults it after §D1/§D2 — TX resolves the selected hash, RX fans out
  over the whole set. Marking a channel default therefore transmits nothing
  new, and **demoting one is a harmless preference change**, not a
  reachability change. This is the one-sentence invariant a reviewer should
  check every future consumer of `primary` against.
- **Invariant strengthened from "at most one" to "exactly one whenever
  ≥1 channel exists".** Today `upsert_channel` guarantees at-most-one
  (`config_store.rs:536-540`) but nothing guarantees at-least-one:
  `upsert_channel(primary=false)` on a one-channel list leaves zero
  (`:545-551`), and both delete paths just shift entries down and drop the
  flag with the removed row (`admin_server.rs:735-751`,
  `provisioning_server.rs:527-543`,
  `protocol/src/staging.rs:286-296`). The strengthened invariant is enforced
  at three layers:

  1. **On upsert** (`firmware-core/src/config_store.rs::upsert_channel`, and
     its mirror `protocol/src/staging.rs::upsert_channel`): after placing the
     entry, if the list is non-empty and no entry is primary, the first
     entry becomes primary. This is a *repair*, not a behaviour change for a
     list that already has one — an `upsert(primary=false)` on a non-default
     channel still leaves the existing default alone.
  2. **On removal** (one shared `remove_channel(secret)` helper in
     `firmware_core::config_store`, called by `admin_server`,
     `provisioning_server` and the staging mirror — see §D6 for which entry
     is promoted). Today those are three hand-rolled shift loops; collapsing
     them into one host-tested helper is the change that makes the invariant
     enforceable at all.
  3. **Defensively at boot** (`ProvisionedConfig::default_channel()` = the
     primary entry, else the first entry, else `None`) for a legacy or
     corrupted blob whose flag was already lost. `ChannelSet::default_hash()`
     derives from the same function, so the dispatcher's notion of "the
     default" and the UI's cannot drift.

  One consequence to state plainly: **there is no "no default" operation.**
  Upserting the current default with `primary=false` and nominating nothing
  moves the default to the first channel rather than clearing it — the
  invariant leaves no other outcome. Unsetting the default is expressed by
  nominating another channel (`add-channel --primary` on it), which is
  exactly the "harmless preference change" above.

- **Naming.** The Rust field stays `primary` (renaming it would touch the
  NVS blob layout for a label change). Every *human-readable* surface says
  **Default channel** and notes the legacy name where confusion is likely —
  the `--primary` help text, the browser's table column and checkbox label,
  and one line in ADR-0002 §7's primary paragraph. `list-channels` keeps its
  `primary` column header for script compatibility, with the CLI's `--help`
  describing it as the default.
- **On-device this is invisible, and that is the point.** The T-Deck has no
  conversation-less compose path (`navigate_to_compose` requires an
  `active_convo` that came from a tapped row, `ui/mod.rs:5255-5267`), so the
  default's only *device* consumer is the boot log and §D4's fallback. Its
  real consumers today are the host CLI and the browser read-back, which is
  where "Default channel" will be printed.

### D4 — Last-used compose channel: RAM only, re-defaulting on boot

**Decision: the last-used channel is volatile UI state, not persisted.**

**Precedence chain** for "which channel does compose open on" — one pure
function, `firmware_core::ui::compose_target::resolve(explicit, last_used,
    default, catalog) -> Option<u8>`:

1. **explicit** — the conversation the user opened (`active_convo`). Always
   present today (§D3's last bullet), so this branch is the only one a
   current T-Deck takes; the rest are exercised by host tests and take over
   the moment a conversation-less compose entry exists.
2. **last_used** — the most recent channel compose was opened for **or** a
   send succeeded on (one field, `UiRuntime::last_compose_channel:
   Option<u8>`, `ui/mod.rs:960-1010`'s neighbourhood), **validated against
   the boot catalog** so a channel removed since the last boot cannot
   resurrect.
3. **default** — `ChannelSet::default_hash()` (§D3).
4. **first in index order** — the documented last resort (§D3 layer 3).
5. **none** — no channel is provisioned; compose is unreachable, and any
   attempt is refused per §D2.

**Why volatile.** Four reasons, in order of weight:

1. **Wrong-thread.** The obvious persisted home is `ProvisionedConfig`, and
   that is the admin_server thread's single mutable source of truth
   (`admin_server.rs:59-67`, `runtime_settings_store.rs:15-36`). A UI-thread
   convenience written there reintroduces exactly the two-writer race that
   `mc_rts` was created to eliminate.
2. **Flash writes for a navigation convenience.** Persisting means a save on
   *every* compose-open to `mc_rts` (the precedent for an additive field is
   `backlight_brightness`, `runtime_settings_store.rs:67-80` — no version
   bump, but a real blob write), against a setting that re-defaults to the
   same value on the next boot in the overwhelmingly common case (one
   channel, or a fixed habit).
3. **The precedent is already volatile.** `active_convo`,
   `contact_list_selected`, `pending_compose_seed` and `channel_items` are all
   RAM-only per-boot UI state (`ui/mod.rs:960-1010`); "where the user was on
   screen" has never survived a reboot in this firmware, and the owner's
   ask ("compose should reopen on the last channel used, falling back to the
   default when that channel has been removed") is satisfied within a boot.
4. **It removes a defensive case rather than adding one.** A persisted
   last-used channel introduces a stale-value failure mode on every boot;
   RAM-only makes the chain's step 2 start empty and fall straight to the
   default, which is the specified behaviour anyway.

If it ever needs to survive a reboot, the path is a **third additive field
in the `mc_rts` blob** (`runtime_settings_store.rs:67-80` is the worked
example), not a `ProvisionedConfig` change — recorded here so nobody
re-derives it as a config-record bump.

### D5 — Unread badges: reuse the existing machinery, unchanged

**Decision: no change to unread indication. The owner's expectation is
correct and §F6 is why.** A group message arriving on a non-viewed channel
produces an unread badge through the *same* path a room post already does:
`UiEvent::IncomingGroupMsg` → `incoming_message_is_unread(active_convo,
channel_hash, true)` → `unread[channel_hash] += 1` →
`build_channel_items(…)` → `screen.set_channels(…)` on the live
`ContactList` (`ui/mod.rs:3421-3464`; room twin at `:3484-3505`).

Nothing in that path is per-channel-count: the counter, the gate and the
badge render are all keyed on the conversation hash, and the hash a channel
message arrives under is `payload[0]` (`main.rs:6033`) — a byte the
fan-out does not change. `PendingChannelAck`'s single slot is keyed on our
*own outbound* frame, so it is unaffected by which channel an inbound packet
belongs to.

**No code assumes "only one channel can receive"**, with one already-
recorded residue: two provisioned channels sharing a 1-byte hash share one
row, one thread and one badge (defect X-4) — a property of the wire format's
1-byte hash (ADR-0001 §1), not of the badge code, and logged at boot rather
than papered over.

The only unread-adjacent requirement this ADR does impose is the one §F5
proved already holds: the catalog `build_channel_items` iterates must
contain every hash the dispatcher can decrypt. Both are built from the same
boot `ProvisionedConfig`, so a channel cannot receive *and* be absent from
the list. §D6's boot-time default check and §D9 defect X-4's duplicate-hash
warning are the assert for it.

### D6 — Removal and the zero state: deterministic promotion, visible refusal

**Invariant: exactly one default whenever ≥1 channel exists; zero defaults
iff zero channels.** Behaviour, per case:

| Case | Behaviour | Where it lives |
|---|---|---|
| Remove the **default** channel, others exist | Promote **the entry that takes its vacated slot** (index `min(removed_idx, count-1)` in the compacted list) — i.e. its successor, or its predecessor when the last entry was removed. Deterministic, local to the shift the removal already performs, and pinned by the existing `del_channel_middle_shifts_left` shape (`protocol/src/staging.rs:529-546`). | `config_store::remove_channel` (+ staging mirror) |
| Remove a **non-default** channel | No promotion; the existing default is untouched. | same |
| Remove the **last** channel | Back to the zero-channel state: `ChannelSet::is_empty()`, GRP_TXT TX/RX unreachable, boot `log::warn!` (`main.rs:1746`) unchanged, `SendGroupMsg`'s empty-set arm unchanged. History for the removed channel **stays on flash** (unreachable; `clear-history` remains the explicit eraser) — removal was never a purge for contacts either. | `config_store` + `main.rs:3741` |
| **Stored default no longer resolves** (legacy/corrupted blob, or a hash absent from the catalog) | Boot: `default_channel()` = primary, else first, else `None` — never a panic, never a silent wrong pick. Compose: step 2/3 of §D4's chain validate against the catalog before use, so a stale value degrades to the *next* step instead of to nothing. | `config_store::default_channel`, `channel_set::default_hash`, `compose_target::resolve` |
| **Send with no resolvable channel** | Refused with a visible reason (§D2's `GroupSendRefused`), never silently dropped. **Unreachable today** by construction (§F5: no catalog row ⇒ no conversation ⇒ no compose), which is why it is specified as a defensive invariant rather than a user journey. | §D2 |

One factual boot line is the operator's only view of the set, and is the
counterpart of F1 row 7:

```
channels: 2 on air (0x3f "family" [default], 0x7a "scouts")   // after A+B
channels: 1 on air (0x3f "family" [default]); NOT on air: 7a "scouts"  // today
channels: none on air — GRP_TXT disabled                      // zero state
```

No pixels; it is the line that makes a silently-dropped channel diagnosable
before Stage B exists (see §Release framing).

Three consequences worth stating explicitly:

- **The promotion rule needs one implementation, not four.** Today three
  call sites hand-roll the compaction shift (`admin_server.rs:737-751`,
  `provisioning_server.rs:531-541`, `staging.rs:291-294`) and a fourth
  (`admin_server.rs:1438`) only *rolls back the count* on an NVS failure,
  with the comment "we cannot fully un-shift" (`:1436-1440`). Extraction to
  `config_store::remove_channel` / `staging::del_channel` is what makes
  "exactly one default" claimable at all, and it is host-testable.
- **Removal is still boot-deferred on air.** Live edits persist to NVS and
  take effect at the next boot (`admin_server.rs:68-72`); this ADR keeps
  that. So "removing the default" is a next-boot event for the radio, just
  as adding a channel is.
- **The zero state is the same state a contacts-only device has always
  been in** — which is the state
  `meshcadet-grptxt-rx-open-on-published-test-channel-secret` is about. The
  empty `ChannelSet` keeps that fix structural: there is no secret to fall
  back to, so a zero-channel device cannot be talked onto a channel at all.

### D7 — No wire, no layout, no interrupt change

- **Provisioning frames:** unchanged. `QUERY_CHANNELS` → N × `RSP_CHANNEL`
  → `RSP_CHANNELS_DONE` already streams a list
  (`firmware/src/admin_server.rs:582-601`,
  `firmware/src/provisioning_server.rs:416-427`), `ADD_CHANNEL` is already
  an upsert (`:686-733`), `DEL_CHANNEL` already removes by secret
  (`:735-757`), and `RSP_CHANNEL` already carries `(index, hash, key_len,
  primary, name)`. **No new frame type, no new field, no version bump.**
- **NVS layout:** unchanged — `ChannelSet` is a boot-time *projection* of
  `ProvisionedConfig`, never persisted. No partition-table change, no
  `layout-baseline.txt` change (`docs/adr/0008`).
- **Interrupts:** none. The fan-out is straight-line compute inside the
  existing dispatcher iteration. The core-0 ledger stays **11/11, 0 free**
  on both boards (`docs/interrupt-budget.md:44,73`); no LOWMED consumer is
  added or moved.
- **App-image budget:** a fixed-size module plus one enum variant is a few
  hundred bytes against 4,998,608 of a 6 MB `factory` partition
  (`firmware/app-image-budget-baseline.txt`, 5% gate) — but
  `xtask verify-partition-budget` is still a required check on the first
  stage that touches firmware, because it is a real build, not an estimate.

### D8 — The T-Deck stays pixel-identical; the refusal surface is content, not chrome

ADR-0018 §D3 is the acceptance criterion for everything here:

1. `cargo test -p ui_sim --test golden_framebuffers` must pass **without**
   `UPDATE_GOLDEN=1` and without a diff to `framebuffers.golden`.
2. `xtask verify-screen-markup-drift` must pass **without a new substitution
   or allow-list entry**.
3. A golden hash that moves is a failure, not an update.

**Does "Primary" appear anywhere on a rendered screen? No — checked, not
assumed.** A tree-wide scan of every `.slint` file finds no occurrence of the
channel concept at all: the only `primary` tokens in markup are
`Theme.text-primary` (a colour, `theme.slint:51`) and `osk.slint`'s `primary`
key styling (`osk.slint:84-114`). The on-device admin menu renders no channel
information (`firmware-core/src/ui/admin_menu.rs` has no channel reference),
and `ChannelItem` carries no default flag
(`firmware-core/src/ui/contact_list.rs:62-74`).

So the §D3 wording change cannot move a pixel: **the words "Primary" and
"Default channel" are rendered only by the browser provisioner
(`provisioner.html`'s table header and checkbox label) and by the host CLI's
stdout.** No golden baseline is updated by this ADR, deliberately or
incidentally, and no rig markup is touched (so the drift guard needs no new
substitution).

| Surface | Change | Pixels |
|---|---|---|
| Groups tab / `contact_list.slint` | **none.** No default badge, no "on air" marker, no row styling, **no re-sorting** (see below). `groups_promo` untouched. | identical |
| Compose / `compose.slint` | **none.** No second banner, no read-only gate for channels. `compose_promo`/`compose_send` untouched. | identical |
| MessageView | only *message content* changes (a `"System: …"` record), exactly the `RoomPostRefused` precedent — no markup change, no new paint. | markup identical |
| Boot log | one `log::info!` line. | n/a |
| Admin/host/browser | wording only (§D9). Not rendered by any rig. | n/a |

**A caution about what the gate can and cannot see.** The `groups_promo` rig
seeds `ChannelEntry` rows *directly* into the Slint model
(`ui_sim/src/contact_list_promo.rs:603-628`) and never calls
`build_channel_items`, so the golden gate is blind to list **ordering**,
**sorting** and **badge-count** logic. That is why "sort the default channel
to the top of the Groups list" is rejected here rather than left open: it
would pass the gate green while moving real on-device pixels, and it would
collide with the existing unread-desc/name-asc sort
(`firmware-core/src/ui/contact_list.rs:140-143`). The gate proves the rigs'
pixels (ADR-0018 §D3's inherited limit, `0018:261-265`); it is not a licence
to re-order a list.

**Why no on-device default affordance:** the Groups row markup carries no
`primary` flag, so adding one means new markup in `contact_list.slint`,
mirrored into the promo rig, and a moved `groups_promo` hash — i.e. a
redesign, which ADR-0018 §D3 explicitly says does not belong in this change.
The flag is visible where it is actionable: `list-channels` and the browser's
(now relabelled) Default column. **Non-default channels stay fully
selectable** — they always were; nothing in the list filters on `primary`,
and nothing will.

### D9 — Tooling: channel share URI, generator warning, name-length refusal

Two defects recon found, specified as fixes:

**(a) The per-click random secret generator is a per-device divergence trap.**
`site/provisioner.js:944-954` fills the field with a fresh
`crypto.getRandomValues` secret on every click. Nothing says that this key
now exists on *one* device only, and a second click silently destroys a key
the operator may have just pasted from another device. Operators provisioning
"the family channel" on two devices this way get two different keys, two
different on-air hashes, and total silence — today compounded by the
single-channel gate, which makes the silence look like the bug this ADR
fixes.

What the UI must say, and when:

1. **On click, if the field is non-empty:** a confirmation, not a silent
   overwrite — "Replace the secret currently in the field? A new key will
   not match any other device's channel unless you give them this one."
2. **On every generate:** the buttons read "Generate new key (this device
   only)" and the status line becomes persistent until the field is edited:
   "New key — no other device has it yet. Share it (below) or copy it before
   adding." The word *new* and the phrase *this device only* are the load-
   bearing ones.
3. **In the empty channel table:** "No channels configured. Add the *same*
   secret on every device that should share a channel."
4. **Extend the existing acknowledgement gate**
   (`channel-secret-ack`, `provisioner.html:296-306`): it already warns the
   key cannot be removed later; add that it also cannot be *shared* later,
   because the device never reads a secret back (`RSP_CHANNEL` carries the
   hash only, ADR-0002 §"the channel secret stays on-device").

**(b) There is no channel share affordance at all** — while contact and room
sharing both exist. Reuse their format and code path:

- **Format.** `meshcadet://channel/add?name=<pct-encoded>&secret=<32-or-64-lowercase-hex>`,
  built on the existing `urlEncode` unreserved-set percent encoder
  (`site/provisioner/contact-uri.js:24-46`, a byte-for-byte port of
  `host/src/main.rs::url_encode`) and the same `build*`/`cardToUri` module
  shape. No `bits` parameter: hex length already encodes 128 vs 256, and
  both consumers validate with the code they already have —
  `parse_channel_secret_hex` (`host/src/main.rs:1251`) and
  `validateChannelSecretHex` (`site/provisioner/validation.js:54-83`). No
  `primary`/`default` parameter: the default is a local policy choice, and
  a share URI must not silently re-point the recipient's default.
- **Scheme.** Deliberately **`meshcadet://`, not `meshcore://`.** A
  MeshCore companion must never treat a MeshCadet channel invite as one of
  its own `contact/add` URIs; an unknown scheme is ignored rather than
  mis-parsed. This also keeps `parse_contact_uri`
  (`host/src/main.rs:1680-1710`) untouched.
- **A secret in a QR is a new class of artifact, and this is a deliberate
  departure from ADR-0002 §7.** That ADR rejected a `password=` parameter
  for room URIs because a room guest password is a *short, speakable*
  secondary credential with a real out-of-band channel (say it aloud), so it
  never needed to be in the URI. A channel secret is the opposite: 128/256
  bits, unspeakable, and it *is* the membership token — there is no
  out-of-band channel that is not the same artifact. Precedent already
  exists for operator-visible secret artifacts: `add-channel --secret` on
  argv, `--secret-file`, `--secret-env`, `gen-channel-secret` piped to
  stdout, and the browser's own password field.
- **Source of the secret for the QR.** It can only come from a value the
  operator already holds — the add-channel form field (browser) or the
  `add-channel` invocation (CLI), because the device never reads a secret
  back. So the affordance attaches to the *write* path, exactly like
  `add-room` printing its URI (`host/src/main.rs` `Cmd::AddRoom`), not to a
  `list-channels` row.
  - CLI: `meshcadet add-channel … --share-uri` prints the URI after a
    successful add. Opt-in, `stderr`-free, never printed by `list-channels`.
  - Browser: a "Share this channel" button beside the secret field, enabled
    only once `validateChannelSecretHex` passes *and*
    `channelSecretConfirmed` is true, rendering the QR with an explicit
    "this QR is a copy of the channel key — anyone who photographs it can
    read and write this channel" line. Cleared by `resetChannelSecretUi`
    (`provisioner.js:970-975`).
- **Parse side** exists in both (a pure function with a round-trip test
  mirroring `contact-uri.test.mjs`'s shape), wired to nothing user-facing in
  this ADR; a "paste a channel invite" input can follow.

**(c) Folded-in small defects** (all ride Stage D unless noted):

- **X-1 Name length: advertised 64, truncated at 32, silently.**
  `protocol::encode_add_channel` clamps to `MAX_NAME_LEN` = 32
  (`protocol/src/provisioning.rs:846`), `codec.js:405` does the same
  (`.subarray(0, MAX_NAME_LEN)`), `host/src/main.rs:899` passes the name
  through unchecked, and the browser input advertises
  `maxlength="64"` (`site/provisioner.html:309`) — a *character* cap where
  the limit is a *byte* cap, and twice the real value. Fix: refuse, don't
  truncate, mirroring the one place the repo already does it right
  (`Cmd::Identity`'s `MAX_NAME_LEN` check, `host/src/main.rs:686-690`):
  host CLI → `anyhow::bail!("channel name must be at most 32 bytes (UTF-8);
  got {n}")`; browser → `validateChannelName` in `validation.js` next to
  the existing `validateDeviceName` (`validation.js:87-101`, which already
  enforces the same 32-byte bound for the device name), refusing on submit
  with the byte count. Keep the wire encoder's clamp as defence in depth.
  **Same class, same fix, `add-contact`:** the contact-name input has the
  identical `maxlength="64"` (`provisioner.html:255`) and
  `encodeAddContact` the identical silent clamp (`codec.js:376`).
- **X-2 No channel share affordance** — (b) above.
- **X-3 The Groups snapshot clamps `key_len` differently from everything
  else.** `main.rs:1591` uses `(ch.key_len as usize).min(ch.secret.len())`
  while `admin_server.rs:596`, `provisioning_server.rs:420` and
  `resolve_channel_secret` all use `key_len_resolved()`. For a corrupted
  NVS blob (`key_len` = 20) the Groups row shows `SHA256(secret[..20])[0]`
  while the on-air hash is `SHA256(secret)[0]` — the row's conversation key
  would not be the on-air one. Unreachable through any shipped writer, but
  it is the exact expression this ADR is consolidating, so **Stage A** makes
  it call `key_len_resolved()` (one line).
- **X-4 Two channels sharing a hash byte produce two Groups rows and one
  thread.** Pre-existing (`messages`/`unread` are keyed by `hash`), no
  longer avoidable once every channel is live. **Stage A**: one boot
  `log::warn!` naming both entries' hashes and names. No UI change (§D8),
  no runtime cap (it would break the legitimate 8-channel case).
- **X-5 `handle_grp_txt`'s mismatch log recomputes the hash to print it**
  (`main.rs:6005` compares, `:6006` calls `channel_hash_var` again). Moot
  once the hash is cached — **Stage A**.
- **X-6 Stale claims asserting the single-channel model**, each updated by
  the stage that changes the behaviour it names:
  `firmware/src/admin_server.rs:70-72` ("the provisioned channel set is not
  yet wired to the radio" — false after Stage B, still true for *live edits*
  and must be reworded to say exactly that);
  `firmware/src/main.rs:3749` ("Only transmit on the provisioned channel;
  silently drop mismatches" — Stage B);
  `firmware-core/src/config_store.rs:473-478` and
  `protocol/src/codec.rs:1268` ("the provisioned channel" — Stage A);
  `docs/adr/0002-provisioning-wire-format.md:421-422` (the primary-flag
  paragraph, which stays correct about the *invariant* — add one sentence
  that the flag is a default, not a gate).

## Staged plan

Ordering rule: **A and B must ship in the same release; they may merge as
separate PRs.** Each alone creates a *new* asymmetric failure mode that is
more confusing than today's symmetric silence — B alone means "your replies
reach the mesh but never come back to you", A alone means "you hear a channel
you cannot answer on". A first, because B's round-trip test needs a
multi-channel RX table to prove anything.

**C** (default semantics + invariant + last-used + wording) changes no
on-air bytes and no pixels, so it may land before, between, or after A/B —
but it should land *before* D, because D's labels describe the semantics C
defines. **D** is host/JS/CLI only, touches no firmware, and is independent
of A–C; it can land first if the review queue is full, at the cost of one
round of copy churn when C relabels the concept.

Nothing in A–D touches unread badges (§D5): that work item does not exist.

### Stage A — RX fan-out (any provisioned channel decrypts)

**Changes.** New `firmware-core/src/channel_set.rs` (the whole §D1 type and
its `try_decrypt`), thin `pub use` shim at `firmware/src/channel_set.rs`
(ADR-0005 pattern). `main.rs`: build the set at `:1736` (and the `hil` arm at
`:1712` via `from_single`), replace `Option<&[u8]>` with `&ChannelSet` in
`on_receive` (`:4549`) and `handle_grp_txt` (`:5995`), keep every
side-effect. Fold in X-3 (clamp), X-4 (duplicate-hash warning), X-5 (log),
X-6 (comments in `codec.rs`/`config_store.rs`).

**Tests (host, `cargo test --workspace`).** `firmware-core` unit tests over
`ChannelSet`:
1. 8-channel set: a packet encrypted under entry 5 decrypts and reports hash
   `hash(5)` — the core "any channel receives" proof.
2. A packet under a secret that is in *no* entry: `None`, and (asserted by
   construction) no call into the decoder — the zero-cost path.
3. Empty set: `None` for a valid packet under the old published test secret
   (`[0x6d;32]`) — the regression test for
   `meshcadet-grptxt-rx-open-on-published-test-channel-secret`.
4. Two entries sharing a hash byte, true key at index 1: decrypts as entry 1
   regardless of index order (proves first-*genuine*-match, not first-match).
5. Mixed 16/32-byte `key_len` set: both widths decrypt, each hashed over
   `key_len_resolved()` bytes.
6. Truncated / misaligned / empty payload: `None`, no panic.
7. Correct hash byte, wrong secret (same hash, different key): `None`
   (MAC failure), no UI event.
8. `secret_for_hash` picks the lowest index under a collision.

Plus the untouched protocol suites must pass unchanged
(`cargo test -p protocol`, golden vectors byte-identical).

**T-Deck risk.** Low but non-zero: the RX path is hot. Blast radius is one
function's body plus a `&ChannelSet` parameter; `handle_grp_txt`'s effects
(history, UI event, log) are untouched, and the fan-out's worst case is
~0.7 ms on core 0 (§F2), invisible to the UI (ADR-0012). No interrupt,
partition or layout change.

**Hardware pass.** Required before *release*, not before merge: the host
tests prove the decision logic, and only a flashed device proves the wiring.
The check is two devices with one shared channel — A sends, B presents it
in conversation `0x<hash>` — which is also the check for Stage B. Advisable
to run A and B's hardware pass together, in one build (conductor builds
once).

### Stage B — TX routing (the selected channel transmits; a refusal is loud)

**Changes.** `SendGroupMsg` resolves through the same set; delete the
compare-and-drop arm (`main.rs:3747-3760`) and its `expect`; `build_ui_grp_txt`
(`:4366`) takes `&ChannelKey`; new `UiEvent::GroupSendRefused` rendered as a
`"System: …"` thread record (the `RoomPostRefused` arm, `ui/mod.rs:3571`).
Fold in X-6 (`main.rs:3749` comment, `admin_server.rs:70-72` reworded to
"live edits take effect at next boot").

**Tests (host).**
1. `qA`: a UI send whose hash resolves builds a frame that decodes under
   *that* channel's secret and not under another's — the round trip
   `ui_send_grp_txt_roundtrip` (`protocol/src/codec.rs:1265`) already
   models, extended to a non-default entry.
2. `qB`: a send whose hash resolves to nothing produces
   `GroupSendRefused`, no frame, no history row — asserted on the pure
   resolution step (`secret_for_hash(unknown) == None`) plus a
   `firmware-core`-level test of the refusal type's construction.
3. Non-default selection transmits: explicitly the 8-entry case where the
   send targets entry 7 with entry 0 marked default.
4. Existing `protocol/tests/tx_frame_wire.rs` and the `grp_txt_v118` golden
   stay byte-identical (§F3).
5. `cargo run -p xtask --bin xtask -- verify-screen-markup-drift` passes with
   no new substitution (no markup touched).

**T-Deck risk.** Lower than A (TX only, no change to what is emitted for a
resolvable hash — the bytes of a default-channel send are provably
identical). The one new UI state is a message body.

**Hardware pass.** Yes, same pass as A: on device, select the non-default
channel, send, confirm the frame appears on a second device and that the
`PendingChannelAck` implicit ack flips the tick when the repeat is heard.

### Stage C — Default-channel semantics, last-used selection, wording

Stage C is **not** a UI feature stage: per §D3/§D5/§D8 nothing a user *sees*
on the T-Deck changes. It is the semantics stage, and it is where the
"exactly one default whenever ≥1 channel exists" invariant is actually made
true.

**Changes.**

1. **Semantics.** Delete `resolve_channel_secret` and its tests; add
   `ProvisionedConfig::default_channel()` (primary, else first, else
   `None`) and `ChannelSet::default_hash()` derived from it. Keep
   `primary_channel` as the raw flag read.
2. **Invariant enforcement.** Promotion-on-upsert in
   `firmware_core::config_store::upsert_channel` **and**
   `protocol::staging::ProvisioningStaging::upsert_channel` (§D3 layer 1);
   a new shared `config_store::remove_channel(secret)` with
   successor-else-last promotion (§D3 layer 2, §D6), called from
   `admin_server`, `provisioning_server`, and `staging::del_channel`'s
   promotion rule mirrored in the protocol crate.
3. **Last-used selection** (§D4).
   `firmware_core::ui::compose_target::resolve(explicit, last_used, default,
     catalog)` (pure, host-tested);
   `UiRuntime::last_compose_channel: Option<u8>` (RAM-only), written by
   `navigate_to_compose` for a channel and read by anything that needs a
   compose target without one. **Nothing is persisted.**
4. **Wording** (human-readable surfaces only — no markup):
   `--primary` help text (`host/src/main.rs:203-207` → "Mark this channel as
   the default: the channel compose opens on. Every provisioned channel
   sends and receives."), the browser checkbox label and table column
   (`provisioner.html:272,310-312`, `Primary` → `Default`, plus "the first
   channel added becomes the default" in the empty state), the browser's
   `add-channel` success text ("Channel added." → "Channel added. Reboot the
   device to put it on air."), and the ADR-0002 §7 sentence from X-6.
5. **Repair-on-boot for legacy blobs:** after `load_provisioned_config`,
   normalize a non-empty list with no primary to "entry 0 is the default"
   (in memory only; the next save persists it). Logged once at `info`.

**Unread badges: no work.** §D5 concludes no change is needed and §F6 is the
evidence; this stage deliberately contains no unread item. The owner's
expectation ("I don't expect a change here with multi-channel") is recorded
as *satisfied by inspection*, not as deferred work.

**Tests (host, all of them).**

- `firmware-core`: promotion on upsert (empty list + `primary=false` → entry 0
  becomes default); upsert of a non-default channel in a list that already
  has one leaves it alone; removing the default promotes the entry that took
  its slot; removing the last entry promotes its predecessor; removing a
  non-default leaves the default alone; `default_channel()` on an empty list
  is `None`; `remove_channel` of an unknown secret is a no-op error, not a
  corrupted count.
- `protocol`: the same four promotion cases against
  `ProvisioningStaging` (`staging.rs:212-296`), plus the existing
  `del_channel_middle_shifts_left` (`:529-546`) unchanged.
- `compose_target::resolve`: all five §D4 branches, including
  `last_used` pointing at a hash absent from the catalog (falls through to
  `default`) and `default` absent (falls through to first) and empty catalog
  (`None`).
- `host/tests/integration.rs`:
  `test_list_channels_multiple_matches_status` stays green **untouched** (it
  already stages a default + a non-default channel and asserts the
  enumeration — the strongest existing evidence that the read-back needs no
  protocol change); add a `MockDevice` case for "delete the default, read
  back, exactly one `primary=true` remains and it is the successor".
- JS: `validation.test.mjs`/`codec.conformance.test.mjs` unchanged (no
  frame change); any label assertions go in the tests that already cover the
  page's copy.
- `cargo run -p xtask --bin xtask -- verify-screen-markup-drift` with **no
  new substitution**, and `cargo test -p ui_sim --test golden_framebuffers`
  **without** `UPDATE_GOLDEN=1` — both must be green because nothing renders
  this concept (§D8).

**T-Deck risk.** Low and local: `upsert_channel`/`remove_channel` are
config-blob writes on the admin_server thread (unchanged persistence path),
and the compose target is a pure lookup. The one behaviour a reviewer should
watch is the legacy-blob repair: it must not write NVS on boot (in-memory
normalization only) — a stray boot write would flash-wear and, worse, could
race the admin thread's first save.

**Hardware pass.** **Yes, and this is the stage that needs it**: the
promotion rule only shows up end-to-end as `list-channels` /
`del-channel` output against a real device's NVS. Cheap to combine with
Stage B's pass — add `del-channel <default>` → `list-channels` → reboot
→ `list-channels` to the same session.

### Stage D — Provisioner share URI, generator warning, name-length refusal

**Changes.** `site/provisioner/channel-uri.js` (build + parse, DOM-free),
`channel-uri.test.mjs` (round-trip + fixture parity with
`contact-uri.test.mjs`), `validation.js` (`validateChannelName`,
`validateContactName`), `provisioner.js` (generator warning + confirm,
share button + QR, share-warning copy, empty-state copy), `provisioner.html`
(`maxlength` + labels + share block), `host/src/main.rs`
(`--share-uri` on `add-channel`, `build_channel_uri`/`parse_channel_uri`
mirroring `build_room_add_uri`/`parse_contact_uri`, name-length refusal).

**Tests.** `node site/provisioner/channel-uri.test.mjs` (round-trip: build →
parse → identical name/secret for ASCII, spaces, `&`, `=`, `#`, multi-byte
UTF-8; uppercase hex rejected; 32-hex and 64-hex both accepted; wrong
scheme rejected); `validation.test.mjs` (33-byte name refused, 32-byte
accepted, multi-byte boundary exact); `cargo test -p host` for the CLI
builders/parsers and the refusal; `site/csp.test.mjs` unchanged (still no
third-party origin — the QR library is already vendored).

**T-Deck risk.** None (no firmware touched). **Hardware pass.** No — but the
`add-channel --share-uri` output should be eyeballed against a real device
once, since it is a new stdout surface next to a live write.

## Release framing: is a guard worth shipping immediately?

**Recommendation: no read-only guard. Ship one boot-time log line instead,
folded into Stage A (or B if A slips), and get A+B into the same release.**

The candidate guard — mark non-default channels read-only in compose, with a
`🔒 Not on air — only the default channel can send` banner modelled on the
room read-only indicator (`compose.slint:588-593`, `set_read_only` at
`:812`) — was weighed and rejected:

1. **It is three touches to a pixel-frozen surface to fix a bug Stage B
   deletes.** New markup in `compose.slint`, a mirrored copy in the
   `compose_promo` rig (ADR-0018 §D4/§D3), plus a new `ComposeGate` concept
   in `UiRuntime` — then all of it reverted when Stage B lands. The golden
   gate would stay green (the rigs never open a channel compose), but the
   drift guard and two screen files churn for one release's worth of
   "read-only" that was never true: those channels *can* send, the firmware
   just refuses to.
2. **It adds a fifth glyph-in-font risk for no gain.** The existing banner
   needed a by-inspection fix to keep its 🔒 off a non-curated emoji size
   (`compose.slint:575-590`). A second banner re-opens that class.
3. **The population is small and self-limiting.** Provisioning a second
   channel today requires deliberately running `add-channel` twice or
   clicking through the browser form twice — and the generator defect (§D9a)
   means anyone who did is already in a louder failure mode (two devices,
   two keys, no traffic at all), which a read-only banner does not explain.
4. **A log line makes it non-silent at zero pixel cost**, and it is the line
   Stage A has to write anyway: `channels: 1 on air (0x3f "family"
   [default]); NOT on air: 0x7a "scouts"` before A/B, `channels: 2 on air
   (…)` after. One wording change, no markup, no rig, no revert — and it is
   the *only* place a user can currently discover which secret is live.
   Note that this line already speaks the post-§D3 vocabulary, so it needs no
   second edit when Stage C lands.

If a visible guard is nonetheless wanted, the cheapest correct one is a
`"System: …"` thread record raised when a send is refused, which is exactly
Stage B's `GroupSendRefused` — i.e. the guard *is* the fix, one stage
earlier. There is no cheaper visible guard than the fix itself, which is the
argument for collapsing the two.

## Consequences

- **A second provisioned channel stops being a silent black hole.** Both
  directions work, and the failure mode when something is genuinely wrong
  (wrong key, no channel) becomes visible instead of silent.
- **One `SHA-256` per inbound GRP_TXT disappears** (the per-packet channel-
  hash recompute), so the common-case RX path is marginally cheaper than
  before, not merely unchanged.
- **`primary` stops meaning "on air" and starts meaning "the default
  channel".** The byte, the wire field and the NVS layout are untouched; the
  meaning is not. Any external documentation or operator habit that read the
  flag as a gate is now wrong — `list-channels` keeps its column so scripts
  do not break, which is why §D9's wording pass matters.
- **The invariant gets *stronger*, not weaker.** "At most one default" was
  enforced only by `upsert_channel`; "exactly one whenever ≥1 channel
  exists" is enforced on upsert, on removal (with a deterministic promotion
  rule) and defensively at boot. A device that today can sit at "channels
  but no primary" cannot after Stage C.
- **One convenience is deliberately not persisted.** The last-used compose
  channel re-defaults at boot (§D4). If that turns out to be wrong in
  practice, the fix is an additive `mc_rts` byte — not a
  `ProvisionedConfig`/`CFG_VERSION` change, and the evidence for that
  distinction is in §F7.
- **Unread indication is unchanged and stays unchanged.** The badge path is
  already per-hash and already covers "message arrives while you are looking
  at something else" (§F6/§D5). The only requirement this ADR adds is that
  the catalog and the on-air set stay the same set, which is what §D6's
  boot check asserts.
- **Live `add-channel`/`del-channel` still take effect at the next boot.**
  This ADR deliberately keeps the boot snapshot (`admin_server.rs:68-72`)
  rather than wiring live channel edits into the radio loop: it is the
  smaller change, it preserves the "a channel change requires a reboot"
  property the boot-snapshot design already documents, and it keeps the UI
  catalog and the on-air set trivially equal (§F5). Stage C makes the
  asymmetry visible in the browser's success text instead of removing it.
- **A hash collision between two provisioned channels is now a real,
  live condition rather than an invisible one**: both rows appear, both
  decrypt that one conversation, TX picks the lower index. Logged at boot
  (X-4), not fixed — 1-byte hashes are the wire format (ADR-0001 §1).
- **`meshcadet://channel/add` puts a channel key in a QR code.** This is a
  deliberate, argued departure from ADR-0002 §7's "no secrets in URIs",
  scoped to a scheme no MeshCore companion parses (§D9b). It is documented
  here because it is the kind of decision that gets re-litigated by a future
  reader who finds the ADR-0002 rule first.

## Alternatives considered

- **One `ChannelSet` versus N separate `Option`s threaded through the
  loop.** Rejected: N-branch plumbing recreates the singular model with more
  places to forget. A single value type makes "which channels are on air" a
  fact computed once.
- **Try every key on every GRP_TXT, no hash pre-filter.** Rejected: it
  turns any 19-byte noise frame with payload type 0x05 into 8 HMACs
  (~0.7 ms) — that *is* a DoS, and the pre-filter removes it for 8 byte
  compares. The pre-filter is also what upstream does, so it is not a
  MeshCadet invention.
- **Cap the fan-out at 2 candidates "for safety".** Rejected: it silently
  breaks the legitimate 8-channel case and buys nothing (§F2).
- **A read-only compose gate as an interim guard.** Rejected — §Release
  framing.
- **Auto-generate a secret when the operator adds a channel with none.**
  Rejected: it institutionalises the per-device divergence trap (§D9a)
  inside the device's own tooling, and the CLI's own advice is already
  "never hand-type; generate and pipe" (`host/src/main.rs:244-255`).
- **Wire live channel edits into the radio loop in the same change.**
  Rejected for scope: the boot snapshot is a separate, testable change and
  the UI would need a live catalog-update event on top of the set.

## Open questions

1. **Should `add-channel --primary` stay opt-in?** Under §D3's strengthened
   invariant it no longer can leave a mystery state: the first channel added
   to an empty list with `primary=false` is auto-promoted to default, so
   "channels but no default" is unreachable rather than legal. That is the
   specified behaviour, not an open question — recorded here because it is
   the one observable difference an operator might notice (adding a channel
   with no `--primary` may still end up the default if it is the only one).
2. **Does a companion-radio pairing flow (out of scope, no such surface in
   this firmware) need primary to mean something more than a default?** If
   one ever lands, §D3 is the sentence it must not contradict.
3. **Should the browser's channel table gain a "Share" column for a secret
   it does not have?** No — it cannot, §D9b. If the UX demand is real, the
   answer is a device-side re-export flow, which would be a secret-hygiene
   decision of its own.

## Out of scope

- Any wire-format, provisioning-frame, NVS-layout or partition change.
- Live (no-reboot) channel edits reaching the radio.
- Any new screen, banner, badge, or row styling — ADR-0018 §D3 forbids
  moved pixels in this change.
- The Heltec board's portrait frames (ADR-0018 §D8's golden axis is its own
  change); nothing here is orientation-sensitive.
- Room-client behaviour, region scoping, telemetry, DMs, adverts.
- Vendoring upstream MeshCore source (repo NOTICE policy).

## Sources

Everything in this ADR is cited to a line in this tree; nothing is
re-measured from a device, and no upstream source is vendored.

- `firmware-core/src/config_store.rs:130,223-268,468-495,516-551` — the
  `Channel` type, `key_len_resolved`, `primary_channel`, the singular
  resolver, the upsert/primary invariant.
- `firmware/src/main.rs:1585-1610,1712-1740,1746-1783,3335-3380,3741-3830,`
  `4353-4378,4549,4690,5986-6050` — boot resolution, dedup gate, TX gate, RX
  fan-in point.
- `firmware/src/admin_server.rs:582-601,686-757` and
  `firmware/src/provisioning_server.rs:416-548` — the per-channel read-back
  and edits that already speak a list.
- `protocol/src/codec.rs:25-30,220-232,276-287,314-330,423-438` and
  `protocol/src/crypto.rs:146-200` — the wire format and the
  MAC-then-decrypt op order, unchanged.
- `protocol/src/staging.rs:34,120-135` — `MAX_STAGING_CHANNELS` and the
  staging single-primary invariant.
- `firmware-core/src/dispatcher.rs:55-95`; `protocol/src/dedup.rs:1-75` —
  the dedup key and its ordering guarantee.
- `firmware-core/src/ui/contact_list.rs:62-146`; `firmware/src/ui/mod.rs:1892-`
  `1925,3571-3600,3952,5255-5290` — the catalog-driven Groups list, the
  refusal-surface precedent, compose entry.
- `firmware/src/ui/screens/compose.rs:575-593,812` — the existing read-only
  banner this ADR declines to duplicate.
- `host/src/main.rs:205,686-690,830-849,888-929,1251-1300,1388-1432,` 
  `1560-1720` — CLI surfaces, name-length precedent, URI builders/parsers.
- `site/provisioner/contact-uri.js:24-46`; `site/provisioner/validation.js:54-`
  `101`; `site/provisioner/codec.js:375-413`; `site/provisioner.js:919-954,`
  `970-975`; `site/provisioner.html:255,296-317` — the tooling surfaces and
  the two defects.
- `docs/adr/0001-charter.md:75-95` (wire interop, no public channels),
  `docs/adr/0002-provisioning-wire-format.md:24,83,421-422` (channel list,
  `ADD_CHANNEL` layout, primary uniqueness), `docs/adr/0005`, `0012`, `0015`,
  `0018:243-265` (pixel gate).
- `firmware-core/src/ui/message_view.rs:30-52` (`incoming_message_is_unread`);
  `firmware/src/ui/mod.rs:974,3421-3464,3484-3522,3457-3461` — the unread
  counter, the channel and room receive arms, and the re-push into an
  already-open `ContactList` (§F6/§D5).
- `firmware-core/src/runtime_settings_store.rs:15-36,44-80,98-115` — the
  `mc_rts` blob's sole-writer rationale, its version, and the
  `backlight_brightness` additive-within-`0x02` precedent (§F7/§D4).
- `firmware/src/ui/mod.rs:960-1010,5255-5267` — the RAM-only per-boot UI
  state this ADR's last-used channel joins, and the compose path that today
  always has an explicit target (§D3/§D4).
- `protocol/src/staging.rs:212-296,529-546`; `firmware/src/admin_server.rs:59-`
  `72,735-757,1415-1445`; `firmware/src/provisioning_server.rs:527-543` —
  the three hand-rolled channel-compaction sites and the NVS-failure
  rollback that "cannot fully un-shift" (§D6).
- `ui_sim/src/contact_list_promo.rs:489-496,603-628` — the `groups_promo` rig
  seeds `ChannelEntry` directly, never through `build_channel_items`, which
  is why the golden gate cannot see list ordering (§D8).
- `docs/interrupt-budget.md:44,73` — 11/11 on both boards, zero spare;
  `firmware/app-image-budget-baseline.txt`; `firmware/partitions.csv:50`.
- `perf_loop_model/src/sim.rs` (`CAD_ACTIVE_MS = 8.192`),
  `perf_loop_model/src/params.rs:153-161` (no on-device crypto timing exists
  for this target — stated, not estimated), `firmware/src/main.rs:2298`
  (`RX_POLL_YIELD_MS = 20`), `firmware/sdkconfig.defaults:102` (240 MHz),
  `protocol/Cargo.toml:14-18` (`default-features = false` ⇒ portable
  RustCrypto backends on xtensa).
