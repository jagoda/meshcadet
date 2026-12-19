# ADR-0020 — Device Config Backup/Restore (`.mcbk`): Logical Format, Chunked Transfer, Journaled Boot-Apply

- **Status:** Accepted (2026-12-19)
- **Deciders:** Maintainer design review
- **Supersedes:** —
- **Implements:** ADR-0001 §4 (physical USB possession = admin authority),
  ADR-0002 (provisioning wire format), ADR-0007 (web-provisioner codec +
  golden-vector CI guard)
- **Code:** `firmware-core/src/config_backup.rs` (`.mcbk` codec, strict
  validator, import state machine, pure apply-target protocol),
  `protocol/src/provisioning.rs` (new config frames), `firmware/src/config_backup_store.rs`
  (NVS journal `mc_bak/pending` + boot apply), `firmware/src/admin_server.rs`,
  `firmware/src/provisioning_server.rs`, `firmware/src/main.rs`,
  `host/src/config_backup.rs`, `host/src/session.rs`, `host/src/main.rs`,
  `site/provisioner/config-backup.js`, `site/provisioner/codec.js`,
  `site/provisioner/session.js`, `site/provisioner.js`,
  `site/provisioner.html`, `xtask/src/golden.rs`

## Context

An admin needs a portable backup/restore path for a device's configuration
so a device can be replaced or reprovisioned without retyping every contact,
channel, room entry, setting, and PIN. The configuration spans several
logical stores today (`mc_cfg` contacts/channels/rooms/admin PIN, `mc_id/name`
device display name, `mc_region/name` region, `mc_rts/rts_blob` effective
runtime settings, `mc_lock/lock_blob` screen-lock PIN, plus learned per-room
session blobs in `mc_room`), and the wire channel is a small-buffer
USB-serial link with a 7-byte frame header and a 512-byte receive buffer.

Two tempting shortcuts are explicitly rejected:

1. **Raw NVS blob copy.** Copying raw NVS partitions/blobs would couple the
   backup format to internal flash layout, include runtime/secret state we
   must never export (the Ed25519 identity seed), and cannot express the
   required hard-exclusions or fresh-room-session semantics.
2. **Live multi-store restore without a journal.** Writing the name, region,
   PIN, runtime settings, config blob, and room-session erasures directly as
   independent flashes while the device runs can leave a half-restored mix of
   old and new stores after a power loss, and exposes consumers to partial
   state.

The restore path must also never read or write the Ed25519 identity
seed/private key: identity is a property of the physical device and stays its
own across a restore.

## Decision

### 1. `.mcbk` v1: canonical logical backup format

A `.mcbk` backup is a compact, fixed-layout, versioned logical encoding
(never a raw NVS copy), independently versioned from `CFG_VERSION` and from
the provisioning wire framing. All multi-byte integers are little-endian.

```text
Outer framing (8-byte header + 4-byte CRC trailer = 12 bytes overhead):
  bytes 0..4   magic       = "MCBK" (0x4D 0x43 0x42 0x4B)
  byte  4      version     = 1
  byte  5      flags       = 0 (no bits defined in v1; any unknown bit rejects)
  bytes 6..8   total_len   = u16 LE, total bytes including header and CRC
  ... body ...
  last 4       crc32       = IEEE CRC-32 (reflected 0xEDB88320, init/final
                             XOR 0xFFFFFFFF) over all preceding bytes

Body header (129 bytes):
  +0..32   source_pubkey[32]          informational public metadata only
  +32      device_name_len (u8, <=32)
  +33..65  device_name[32]            UTF-8 + zero padding
  +65      region_name_len (u8, <=31)
  +66..97  region_name[31]            region-rule validated + zero padding
  +97      notif_visual (0/1)
  +98      notif_audible (0/1)
  +99      lock_flags (known bits 0x03)
  +100..102 lock_timeout_s (u16 LE, 15..=3600)
  +102     screen_sleep_timeout_s (u8, 0..=120)
  +103     backlight_brightness (u8, 10..=100)
  +104     lock_pin_len (0 or 4)
  +105..109 lock_pin[4]               ASCII digits when len=4, else all zero
  +109     admin_pin_len (u8, <=16)
  +110..126 admin_pin[16]             UTF-8 + zero padding
  +126     contact_count (u8, <=16)
  +127     channel_count (u8, <=8)
  +128     room_count (u8, <=contact_count)

Per contact (67 bytes):
  pubkey[32] | telemetry_enable(0/1) | role(0 chat | 3 room) | name_len(1) |
  display_name[32]

Per channel (67 bytes):
  secret[32] | key_len(16 | 32) | primary(0/1) | name_len(1) | name[32]

Per room (49 bytes):
  pubkey[32] (links to a ROLE_ROOM contact) | guest_password_len(1) |
  guest_password[16]
```

Sizes: minimum 141 bytes (no entries), maximum
`12 + 129 + 16×67 + 8×67 + 16×49 = 2533` bytes (the worst case moves in 20
chunks of at most 128 bytes). Every length field is bounded, every fixed-width
text field must be zero-padded beyond its declared length, and encoding is
canonical: `encode(decode(bytes)) == bytes` is enforced as part of strict
decoding.

**Included:** all contacts (pubkey, telemetry flag, role, display name); all
channels (secret, key_len, primary flag, name); room entries (linked contact
pubkey + guest password); device display name; region name; effective
`RuntimeSettings` fields (`notif_visual`, `notif_audible`, `lock_flags`,
`lock_timeout_s`, `screen_sleep_timeout_s`, `backlight_brightness` — derived
`contact_telemetry`/`contact_count` are excluded and recomputed from the
restored contacts); screen-lock PIN; admin PIN from `ProvisionedConfig`; and
the source device's public key as informational metadata only.

**Hard excluded:** the Ed25519 identity seed/private key (never read,
serialized, imported, or written by this feature), message history
(`mc_hist`/legacy), learned room session state (`sync_since`, `permissions`,
`out_path` are not encoded and restore resets each room to fresh
`Guest`/zero state), inbound replay state, advert timestamp, battery
state/calibration, GPS baud, the provisioning flag, and the radio preset
(restore always uses the default locked ADR-0001 preset).

**Strict decoder / validation semantics:** reject unknown magic, version,
flags, boolean bytes, roles, key lengths; reject declared/actual length or
CRC mismatches, truncation, trailing bytes, non-zero padding, non-canonical
encodings, invalid UTF-8 names/PINs/passwords, invalid region names; enforce
capacity counts (16 contacts, 8 channels), unique contact pubkeys, unique
channel secrets, unique room pubkeys, every room linked to a `ROLE_ROOM`
contact and every `ROLE_ROOM` contact carrying a room entry, exactly one
primary channel whenever channels are non-empty, lock PIN unset or exactly 4
ASCII digits, admin PIN length, settings ranges, and the lockout fence
(lock-enable requires a lock PIN). Decoded conversions produce a
`ProvisionedConfig` (default radio preset; room session state reset) and a
`RuntimeSettings` (derived telemetry/count).

**Secret policy:** a `.mcbk` file is an **unencrypted bearer secret** — it
contains channel secrets, room guest passwords, admin PIN, and lock PIN.
Nothing in firmware, host CLI, web provisioner, or diagnostics prints or logs
backup bytes: logs emit only lengths/offsets/counts/errors, host errors name
paths/lengths/rejection reasons only, the web diagnostics raw-RX log redacts
config-export/import chunks to byte counts, and both CLI/UI summaries expose
only non-secret metadata (`source_pubkey`, names, counts, region, lock/PIN
set booleans, notification booleans). Export files are written mode 0600 via
a sibling temp file + fsync + atomic rename; overwriting requires `--force`.

### 2. Provisioning frames and chunking (extends ADR-0002)

New command frames (0x30 `SET_RADIO_PRESET` and 0x60 `SET_LOCKS` stay retired;
nothing reuses them):

| Frame | Direction | Payload |
|-------|-----------|---------|
| `EXPORT_CONFIG (0x73)` | host→device | (empty) — stream canonical `.mcbk` |
| `IMPORT_CONFIG_BEGIN (0x74)` | host→device | `version(1) \| total_len(2 LE) \| crc32(4 LE)` |
| `IMPORT_CONFIG_CHUNK (0x75)` | host→device | `offset(2 LE) \| data_len(1) \| data(<=128)` (max 131 B) |
| `IMPORT_CONFIG_COMMIT (0x76)` | host→device | (empty) |
| `IMPORT_CONFIG_ABORT (0x77)` | host→device | (empty) |
| `RSP_CONFIG_CHUNK (0x91)` | device→host | `offset(2 LE) \| data_len(1) \| data(<=128)` (max 131 B) |
| `RSP_CONFIG_DONE (0x92)` | device→host | `total_len(2 LE) \| crc32(4 LE) \| version(1)` |

`response codes` add `ERR_CONFIG_INVALID = 0x0B` (malformed/unsupported
backup data, bad BEGIN fields, CRC/schema/semantic failure) and
`ERR_CONFIG_SEQUENCE = 0x0C` (out-of-sequence frame, gap/overlap/overrun
chunk, or COMMIT with incomplete staging), identical in both firmware servers.
The `crc32` carried in BEGIN/DONE is the backup's IEEE CRC-32 over all bytes
excluding the 4-byte CRC trailer; BEGIN records it (it cannot be checked
against data not yet received) and COMMIT/full-receipt enforces it, including
the backup trailer itself.

Why chunking: the firmware RX buffers are small; updating
`firmware-core::rx_loop_guard::MAX_VALID_REQUEST_PAYLOAD_LEN` and the host/web
payload guards to 131 bytes admits the largest chunk frame while keeping the
full backup off any single wire frame. `FRAME_IMPORT_CONFIG_CHUNK` is added to
`firmware-core::prov_diag`'s secret-bearing redaction set alongside the
channel-secret frames.

**Export (`EXPORT_CONFIG`):** empty request, read-only/idempotent on both
servers. The device builds the canonical backup from its live provisioned
config + stores (`admin_server`) or its current staging/defaults + device
name/region (`provisioning_server`), streams contiguous `RSP_CONFIG_CHUNK`
frames from offset 0, then `RSP_CONFIG_DONE`. No flash writes; the identity
seed is never read (only `identity.pubkey` is passed as source metadata).

**Import state machine:** BEGIN validates version and length bounds
(`MIN_BACKUP_LEN..=MAX_BACKUP_LEN`) and resets any prior session. CHUNK must
be contiguous from offset 0; an exact retry of already-staged bytes is
idempotently accepted (offset < staged_len with identical bytes), while a gap,
mismatched overlap, partial overlap, or overrun rejects with
`ERR_CONFIG_SEQUENCE` and clears the session. No flash writes happen before
COMMIT. COMMIT requires exact total length, CRC-32 match, and full strict
schema/semantic validation, then writes the entire canonical backup blob to
the NVS journal `mc_bak/pending` as a single blob commit point. On success the
server replies `RSP_OK`, dwells 250 ms to drain USB (the same guard
`FRAME_COMMIT_PROVISIONING` uses), and reboots (`provisioning_server` returns
to main; `admin_server` returns `true` so its spawn closure calls
`esp_restart()`). Repeated COMMIT is idempotent if the journal already holds
the same canonical bytes (no rewrite). ABORT clears the staging/session
(idempotent `RSP_OK`); invalid input/protocol errors clear the session and
reply the appropriate `RSP_ERROR` code. Device logs emit only
offsets/lengths/counts/errors, never staged or backup bytes.

### 3. Journaled atomic apply at boot

Early in `firmware/src/main.rs::run()`, immediately after taking the NVS
partition and **before any config/UI/runtime reader**, the device checks
`mc_bak/pending`. If present, it strictly decodes/validates the journal and
applies it idempotently through the pure `BackupApplyTarget` protocol in
`firmware_core::config_backup`:

1. Read old config room hashes (for session-store erasure) and collect both
   old and new room hashes (`pubkey[0]`).
2. Erase dedicated room-session blobs+epochs for both old and new hashes
   **before** persisting the new config (crash-safe: if a later write fails
   the retry can still recover the old hash list from the old config).
3. Write device display name (`mc_id/name` only — never `mc_id/seed`).
4. Write region (`mc_region/name`).
5. Write screen-lock PIN (`mc_lock/lock_blob`).
6. Write runtime settings (`mc_rts/rts_blob`).
7. Save `ProvisionedConfig` with `prov=1` (`mc_cfg/cfg_blob` + `mc_cfg/prov`).
8. Erase the journal **last** (`mc_bak/pending`).

Any failure keeps the journal intact and fails closed: the boot logs the
failure (non-secret error only), delays briefly, and calls `esp_restart()`
rather than letting consumers start against a half-applied mix of stores.
Every step is idempotent, so the next boot retries the complete apply safely.
The apply target has no operation that can touch the identity seed, history,
replay, advert, battery, or GPS stores. Learned room sessions are erased for
old and new room hashes so restored rooms re-login fresh.

### 4. Clients

- **Host CLI:** `meshcadet --port <P> export-config --output <PATH>
  [--force]` validates the streamed chunks/CRC/schema in memory and writes the
  unencrypted file atomically at mode 0600 via a sibling temp file (refuses an
  existing destination without `--force`, cleans the temp on error); no bytes
  or secrets are printed. `meshcadet --port <P> import-config --input <PATH>
  [--yes]` reads/validates locally first, prints only a non-secret summary and
  the unencrypted-bearer-secret warning (plus a source-pubkey mismatch note),
  requires interactive confirmation unless `--yes` (non-TTY without `--yes`
  fails), sends chunked BEGIN/CHUNK/COMMIT with idempotent retries, sends a
  best-effort ABORT on failure, and treats a post-COMMIT disconnect/reboot as
  expected success with a reconnect/verify note.
- **Web provisioner:** a new "Backup & restore device config" panel with a
  permanent warning (unencrypted; contains channel secrets, room guest
  passwords, admin PIN, lock PIN; identity seed/private key is NOT included;
  history is NOT included/cleared). Export reads the config, shows only a
  non-secret summary, and offers an explicit `.mcbk` Blob/anchor download (no
  auto-download); the in-memory raw bytes and decoded secret object are
  zeroed on cancel/disconnect/after summary. Import parses/validates the file
  locally before any serial traffic (summary + rejection of bad
  magic/CRC/version/truncation/semantics), warns when the source pubkey
  differs (device keeps its own identity), requires an acknowledgement
  checkbox plus a native `confirm()` for whole-config replacement, shows
  chunk progress, sends ABORT on failure, and reports device reboot/reconnect
  on success. `site/provisioner/config-backup.js` is a DOM-free hand port
  guarded by xtask-generated golden vectors
  (`gen-config-backup-golden-vectors` + `config-backup.conformance.test.mjs`,
  alongside the existing protocol golden-vector conformance test). The
  developer diagnostics log redacts secret-bearing config transfer chunks to
  byte counts.

## Alternatives Considered

### A. Raw NVS partition/blob backup
Rejected: ties the backup to flash layout/internal `CFG_VERSION`; cannot
exclude the identity seed or runtime state cleanly; restoring raw blobs would
overwrite `mc_id`/seed and history-adjacent keys; fails the "logical,
versioned, independently evolvable" requirement and cannot reset learned room
state.

### B. Live multi-store write without a journal
Rejected: applying device name, region, lock PIN, runtime settings, config
blob, and room-session erasures as separate writes while running leaves a
window where a reset/power loss produces a mixed configuration; there is no
single atomic commit point and consumers can observe partial restore. The
journal + boot-apply protocol gives one durable commit point and fail-closed
retry semantics.

### C. Single huge config frame or JSON backup
Rejected: a single frame would exceed the small firmware RX buffers and the
131-byte request-payload guard; JSON would inflate the worst case beyond the
chunk budget and add parsing ambiguity. The fixed-width canonical binary
format + 128-byte chunks is deterministic and strict-decoder friendly.

## Consequences

- Backup format v1 is intentionally strict (v1 only; no legacy `.mcbk` files
  exist), with independent versioning from the wire protocol and internal
  config blob. Future schema changes bump `version` and reject older/newer
  unknown versions rather than guessing.
- A restore replaces the whole configuration and reboots the device;
  identity (Ed25519 seed/pubkey) and message history are untouched. Rooms
  re-login because learned session state is intentionally reset and erased.
- The backup file is a bearer secret; operational handling must protect it
  like channel keys/PINs. Losing it does not compromise identity, but leaking
  it discloses the exported secrets.
- `site/provisioner/config-backup.js` is a second hand-maintained
  implementation of the backup schema; the xtask golden-vector conformance
  guard plus both Rust/JS local tests make schema drift a CI failure.
