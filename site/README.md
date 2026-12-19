# site/

Source for the MeshCadet GitHub Pages project site
(`https://jagoda.github.io/meshcadet/`), deployed by
`.github/workflows/pages-deploy.yml` on every push to `main` that touches
this directory. `.github/workflows/pages-check.yml` runs the relative-path
regression guard (below) on every PR that touches this directory, without
building or publishing anything.

**Vocabulary the page must stay consistent with.** The on-device UI has two
tabs: **Contacts** (direct-message peers) and **Groups** (a unified list of
provisioned channels and room-server connections, visually distinguished).
Any prose or screenshot referencing "Messages"/"Channels" as tab names is
stale — see `#screenshots` and `#about` below. Room servers are a **guest
read/post client only**, acquired the same out-of-band-only way as every
other contact: an admin provisions the pubkey + name + guest password over
USB (CLI `add-room` or this site's `provisioner.html` **Room servers**
panel), or the device scans a room QR/link. There is no advert, no
discovery. Once provisioned, the device logs in with the guest password,
drains the server's stored backlog (up to 32 posts) into history, then reads
and posts live — the same as any other Groups-tab entry. MeshCadet is never
itself a room server: no remote admin, no ACL management, guest-level
read/post only. `index.html`'s `#about` and `#getting-started` sections and
the root [`README.md`](../README.md#room-servers-readpost-client-only) are
the two other places this same flow and its non-goals are documented — keep
all three in sync.

## Structure

- `index.html` — the landing page. Sections are self-contained
  `<section id="...">` blocks (`#about`, `#screenshots`, `#getting-started`,
  `#design`, …), in that reading order after the hero — what it is, then
  proof (screenshots), then how to get started, then the deeper design/scope
  note — and linked from the top nav in the same order; add a new one the
  same way and it shows up in nav + on the page without touching anything
  else. `#about` ("What it does") is a `.card-grid` of the core feature/policy
  points. `#screenshots` holds one gallery per board: a `.screenshot-grid`
  of five device-resolution (320x240) T-Deck Plus renders, then a
  `.screenshot-grid-portrait` of seven 240x320 Heltec V4 renders plus the
  single landscape Compose frame (`.screenshot-card-landscape`) — each in a
  subtle rounded-corner + drop-shadow `.screenshot-card` frame
  (`styles.css`); the portrait grid caps its images at their native 240px so
  nothing is upscaled. See the `assets/` bullet below for provenance and
  regeneration. `#getting-started` is the flash →
  provision → message flow: three numbered `.steps` cards, each with a CTA to
  `flash.html` / `provisioner.html` / the project docs, plus a subtle Web
  Serial browser-requirement note. `#design` closes the page with the
  project's scope/philosophy note and the no-warranty disclaimer, right
  before the footer. Two placeholder comments at the bottom of `<main>` mark
  likely next sections (hardware/build gallery, roadmap). The top nav is the
  same 7 items in the same order on `index.html`, `flash.html`, and
  `provisioner.html` — the four story anchors, then `flash.html` /
  `provisioner.html`, then GitHub; whichever tool page you're on marks its own
  nav item with `aria-current="page"` instead of linking to `flash.html` /
  `provisioner.html`.
- `flash.html` + `flash.js` — the two-path web flasher: **Fresh install**
  (erases the whole chip) vs **Upgrade** (writes only the app region,
  preserves device identity/config/history). Both paths drive a shared
  hand-rolled `esptool-js` flow (no `esp-web-tools`/`<esp-web-install-button>`
  dependency at all — see ADR-0011) plus a shared page-level status bar +
  expandable console. **Board selection is manual and required**: the page
  supports the T-Deck Plus (landscape, physical keyboard) and the Heltec V4
  (portrait, touch), both ESP32-S3 with the same native USB
  VID/PID (`303A:1001`), so nothing observable at connect time says which is
  plugged in — there is deliberately no default board, every connect button
  stays disabled until one is picked, and both paths verify the downloaded
  image's board slug and partition fit before any device I/O (see
  `esp-app-descriptor.js` / `partition-layout.js` below). A wrong-board write
  is a damage path (SPI/I2C onto power-rail and FEM-control pins), not just a
  boot failure. An on-page **"Which board do I have?"** helper (`#which-board`)
  answers it from the device itself — physical shape and screen orientation,
  keyboard presence, and whether the display was a kit the owner fitted — and
  names the Heltec V4's hardware caveats (battery metering through its own
  switched divider and 3.3 V transmit guard, audible notifications only with the
  optional kit buzzer module fitted, while visual notifications blink the
  panel backlight without it and the firmware cannot detect whether the
  module is present, unverified GPS, no antenna detection), plus the fact
  that every release from 0.10.0 on carries a board-named image for both
  boards, rather than leaving them for the user to discover after flashing.
  `esptool-js` is vendored locally (`vendor/esptool-js.js`,
  not CDN-imported — see that file's own header and `flash.js`'s header for
  why: meshcadet-flasher-cdn-import-unpinned-integrity, same rationale as
  `provisioner.js`'s `qrcode` vendoring below), since this page's entire
  function is writing firmware to an attached device over WebSerial and a
  compromised CDN edge/DNS there means total device compromise. `flash.js` fetches
  `api.github.com/repos/jagoda/meshcadet/releases` client-side to populate
  the version dropdown (shared by both paths), then writes either
  `firmware/<tag>/manifest.json`'s merged-image parts for the selected board
  (Fresh, shape-checked by `flash-manifest.js`'s `resolveFreshInstall`) or
  `firmware/<tag>/<app_asset>` from `firmware/<tag>/update-meta.json`
  (Upgrade, gated on the shared `upgrade_safe` and resolved per board through
  its `builds[]` entries, shape-checked by `upgrade-gate.js`'s
  `isValidUpdateMeta`/`resolveUpdateMetaApp`) — **not** directly at the
  GitHub Release asset, which
  is cross-origin-blocked (no `Access-Control-Allow-Origin` on the
  release-asset redirect chain, verified live). See ADR-0006
  (`docs/adr/0006-web-flasher.md`) for the version-selector/mirror design,
  ADR-0009 (`docs/adr/0009-two-path-flasher.md`) for the two-path split, and
  ADR-0011 (`docs/adr/0011-unified-esptool-js-flasher.md`) for why Fresh
  install also moved onto the hand-rolled flow;
  `.github/workflows/pages-deploy.yml`'s "Mirror recent release firmware
  assets" step populates `firmware/<tag>/` at deploy time (git-ignored, not
  checked in — see below).
- `esp-app-descriptor.js` — DOM-free read of ESP-IDF's `esp_app_desc_t`
  (`magic 0xABCD5432`, `version[32]` at `+0x10`) at `0x20` of an app image or
  `0x10020` of a merged image, and the board-slug comparison both flash paths
  run against the selected board (`tdeck-plus` / `heltec-v4`). Fails closed
  on a missing magic or a mismatched slug. The one compatibility exception is
  a board-less (pre-per-board) release for the T-Deck Plus: its images
  predate the slug and carry ESP-IDF's `"1"` fallback, so a version that is
  not a known board slug is accepted only on that path — a known board slug
  still has to match the selection. The vendored esptool-js has no
  descriptor parser, and `esptool image_info` only inspects offset 0 of a
  merged bin (the bootloader), which is why this slices the image itself.
  Tested under plain `node` via `esp-app-descriptor.test.mjs`, run by
  `pages-check.yml`'s `check` job; that test also asserts its constants still
  equal `xtask/src/app_desc.rs`'s, the build/release-time half of the same
  guard.
- `partition-layout.js` — DOM-free partition-table read plus the
  image-vs-partition size gate: parses `esp_partition_info_t` entries out of a
  merged image (table at `0x8000`), finds the `factory` app partition, and
  refuses when the app bytes that follow it do not fit; an app-only (Upgrade)
  image carries no table, so its size is checked against the `factory` bounds
  mirrored from `firmware/partitions.csv` (the test parses that CSV and fails
  on drift). This is the check whose absence let a 6.8 MB app be written into
  the 6 MiB partition — `espflash` compared against the chip's 16 MB flash
  instead, and the bootloader then refused to boot. Tested under plain `node`
  via `partition-layout.test.mjs`, run by `pages-check.yml`'s `check` job.
- `flash-image-encoding.js` — the Uint8Array -> Latin-1 binary-string
  conversion `flash.js`'s Fresh and Upgrade paths both apply to a downloaded
  firmware image before handing it to esptool-js's `ESPLoader.writeFlash`,
  which requires that shape for `fileArray[].data` (calls `.charCodeAt()` on
  it internally) and throws `TypeError: ...charCodeAt is not a function`
  partway into the write — after Fresh install's full-chip erase has already
  started — if handed a Uint8Array instead. DOM-free, tested under plain
  `node` via `flash-image-encoding.test.mjs`, run by `pages-check.yml`'s
  `check` job; the real write-past-erase confirmation is a manual
  hardware step, same as the rest of this page's esptool-js mechanics — see
  `docs/adr/0011-unified-esptool-js-flasher.md`.
- `flash-manifest.js` — DOM-free validation for the Fresh-install path's
  `manifest.json` shape and per-board build selection:
  `resolveFreshInstall` picks the entry whose `chipFamily` AND `board` match
  the connected device and the selected board, returns a user-facing refusal
  reason otherwise (`resolveFreshInstallParts` is the `parts`/`null` view of
  the same decision), and fails closed on a wrong-board or malformed
  manifest — same "fail closed" contract as `upgrade-gate.js`'s
  `isValidUpdateMeta` for `update-meta.json`. A build with no `board` field
  is the pre-per-board release shape and resolves only for the T-Deck Plus
  (`BOARDS[].acceptsBoardLessBuild`): those releases predate the Heltec V4,
  so a board-less image can only be a T-Deck Plus one; the Heltec V4 entry
  refuses it. Tested under plain `node` via `flash-manifest.test.mjs` (which also asserts
  `flash.html`'s board radios match `BOARDS` and that no board is
  preselected), run by `pages-check.yml`'s `check` job — see
  `docs/adr/0011-unified-esptool-js-flasher.md`.
- `upgrade-gate.js` — DOM-free validation for the Upgrade path's
  `update-meta.json` gate: `isValidUpdateMeta` checks the shared
  `upgrade_safe` and top-level `app_asset`/`app_offset` shape, and
  `resolveUpdateMetaApp` picks the SELECTED board's
  `{board, app_asset, app_offset}` out of `builds[]` (falling back to the
  legacy top-level unsuffixed T-Deck Plus app for old releases). Both fail
  closed (Fresh install only) on anything else — a missing field, a wrong offset, a
  board/asset mismatch, or an asset name that doesn't match `release.yml`'s
  naming convention (guards against path traversal via a malformed/corrupted
  metadata file). Tested under plain `node` via `upgrade-gate.test.mjs`, run
  by `pages-check.yml`'s `check` job — see
  `docs/adr/0009-two-path-flasher.md` D2.
- `provisioner/codec.js` — pure-JS port of the USB-serial provisioning wire
  protocol (`protocol/src/provisioning.rs`): frame encode/decode, CRC-16/ARC,
  `find_magic_start` log-noise resync, and the payload codecs a browser
  provisioner page needs — including `FRAME_QUERY_ADVERT`/`FRAME_RSP_ADVERT`
  (`encodeQueryAdvert`/`decodeRspAdvert`), the query/response pair the device's
  signed self-advert "biz card" travels over (see the `provisioner.html +
  provisioner.js` bullet below, "Format B"). No build step — plain ES module.
  Guarded against drift from the Rust codec by
  `provisioner/codec.conformance.test.mjs` + `xtask --bin
  gen-prov-golden-vectors`, run by `pages-check.yml`'s `codec-conformance` job
  on every PR touching either side. Locally, `node --test
  site/provisioner/*.test.mjs` runs the whole provisioner suite including that
  guard — the conformance script generates its own golden vectors (via
  `cargo run -p xtask`) when it isn't handed a path, so it needs a Rust
  toolchain on `PATH` and fails loudly without one. See `docs/adr/0007-provisioner-codec.md`
  for the full design (why pure JS instead of WASM, and the client-side
  security model the rest of the provisioner page must uphold).
- `provisioner/config-backup.js` — DOM-free pure-JS hand port of
  `firmware-core/src/config_backup.rs`: the canonical `.mcbk` v1 logical
  backup schema (fixed-width fields, strict validation, IEEE CRC-32),
  non-secret summary, secret-scrub helper, and 128-byte import chunker. No
  build step; guarded against Rust schema drift by
  `provisioner/config-backup.conformance.test.mjs` +
  `xtask --bin gen-config-backup-golden-vectors` (run by `pages-check.yml`'s
  `codec-conformance` job), with local format/validation/UI-hygiene tests in
  `provisioner/config-backup.test.mjs`. A `.mcbk` file is an unencrypted
  bearer secret (channel secrets, room guest passwords, admin PIN, lock PIN)
  and never includes the Ed25519 identity seed/private key or history.
- `provisioner/session.js` — async Web Serial transport + session
  orchestration (`send_recv_with_retry`, the `recv_frame` accumulation loop,
  `find_magic_start` resync, the two-frame `QUERY_STATUS` ->
  `RSP_STATUS`+`RSP_IDENTITY` handshake) driving `codec.js`. A fresh async
  reimplementation of the relevant `host/src/session.rs` orchestration for
  the browser's single-threaded event loop — `host/src/session.rs` itself is
  read only as a reference and is never modified by this or any downstream
  provisioner mission (see `docs/adr/0007-provisioner-codec.md`, Finding 2).
  M1 (the walking-skeleton mission) exposed only the read-only
  `queryStatus()`; M2 (the config mission) layers the non-sensitive
  provisioning **write** commands on the same retry/resync core:
  `listContacts`/`listChannels` (streamed enumeration), `addContact`/
  `delContact`, `addChannel`/`delChannel`, `setNotifDefaults`,
  `setDeviceName`, and `commit` — each a thin `#sendAndExpectOk`/
  `#streamUntilDone` wrapper mirroring the correspondingly named
  `host/src/session.rs` method. In-place editing mirrors the CLI's
  `update-contact`/`update-channel`/`update-room` via `updateContact`/
  `updateChannel`/`updateRoom` (`FRAME_UPDATE_CONTACT`/`_CHANNEL`/`_ROOM`):
  contact rows expose a live telemetry checkbox and inline rename, the
  Channels panel has a rename-by-secret form (secret scrubbed on every exit
  path), and room rows have an inline rename preserving credentials/extras.
  M2's sensitive-data mission adds the last
  three: `setPin` (masked admin PIN — scrubs its own payload buffer after
  send), `exportHistory` (streamed `RSP_HISTORY_ENTRY` -> `_DONE`, oldest-
  first, with the same bounded stray-frame tolerance as
  `Session::export_history`), and `clearHistory`. The
  `meshcadet-usb-advert-card` campaign's web child adds `queryAdvert`
  (mirrors `Session::query_advert`): sends `FRAME_QUERY_ADVERT` carrying the
  BROWSER's real wall-clock unix time (the device has no RTC), and returns
  the device's signed self-advert card via `codec.js`'s `decodeRspAdvert`
  after the same structural sanity check the host CLI performs. That mission
  also fixed a real defect this frame type exposed:
  `#tryExtractFrame`'s false-`PROV_MAGIC` plen guard was hardcoded to
  `MAX_RSP_HISTORY_ENTRY_PAYLOAD` (73 B), which would have misclassified any
  genuine `RSP_ADVERT` frame (up to `MAX_ADVERT_CARD_LEN` = 134 B) as log
  noise; it now tracks the larger of the two, mirroring
  `MAX_VALID_FRAME_PAYLOAD_LEN` in `host/src/session.rs`. Regression-guarded
  by `provisioner/session.smoke.test.mjs` (a mocked-Web-Serial orchestration
  test — no Rust counterpart to golden-vector against, unlike `codec.js`),
  run by `pages-check.yml`'s `check` job. Busy-device pacing is factored
  into the pure modules below: `waitForHostRxArmed()` gates the first frame on
  firmware's readiness marker, read attempts sit above the measured ~1 s
  service time, flash-bound commands get a longer budget with
  mutating-backoff retries, `exportHistory` is sent exactly once and waited on
  instead of retried, every command starts by discarding buffered stray
  replies, and a command only hands the queue to the next one after every
  duplicate reply has drained and the line has been quiet for the settle
  window.
- `provisioner/ready-marker.js` — the exact `serial: host RX armed`
  readiness-marker contract (firmware-core's `HOST_RX_ARMED_MARKER`) plus
  the ≤4 s fallback used by `session.waitForHostRxArmed()`. Host-tested
  (`provisioner/ready-marker.test.mjs`, which also reads the firmware source
  so the two cannot drift).
- `provisioner/command-pacing.js` — pure per-command timing policy:
  read-only vs. flash-bound vs. single-shot-stream classification, the
  attempt/total budgets (2 s reads — above the T-Deck Plus's measured ~1 s
  service time — 3 s flash, 2 s/2.5 s for the optional device-info probe), the 1 s
  busy-device wait instead of an immediate read retry, the between-command
  settle rule (`decideLinkSettled`: every known duplicate copy answered AND a
  quiet window with no bytes), the 500 ms → 4 s capped mutating retry backoff,
  and the streaming liveness/deadline decision. Host-tested
  (`provisioner/command-pacing.test.mjs`).
- `provisioner/stray-frame.js` — pure classification of a received reply as
  expected, device error, recognized-but-unexpected stray (bounded discard)
  or unrecognized protocol corruption. Shared by the in-wait tolerance and
  the between-command frame-hygiene drain. Host-tested
  (`provisioner/stray-frame.test.mjs`).
  `provisioner/session.busy-device.test.mjs` covers the transport half:
  marker wait/fallback, no duplicate flash-bound send, mutating backoff, a
  second connect read held back until the first command's duplicate reply and
  quiet window settle, a missed first attempt not shortening the next
  command's budget, one-shot history export, and pre-buffered stray discard.
- `provisioner/diag-flag.js` — the developer-only diagnostic-log switch:
  the pure `isDiagnosticLogEnabled(hash)` decision (exact `#diagnostic_log`
  only) plus a one-shot `location.hash` read. No query parameter, no product
  control. Host-tested (`provisioner/diag-flag.test.mjs`).
- `provisioner/diag-panel.js` — builds the diagnostic panel in JavaScript and
  mounts it only when that flag is on. With the flag off the document gets no
  panel, log, controls, or placeholder text. Host-tested against a recording
  stub (`provisioner/diag-panel.test.mjs`; this repo has no browser DOM
  harness by design).
- `provisioner/diag-log.js` — pure formatter for the diagnostic log:
  ISO-8601-ms timestamps, escaped text + hex for every received chunk, and
  fixed TX/RETRY/SIGNALS/ERROR line shapes. DOM-free and host-tested
  (`provisioner/diag-log.test.mjs`). `session.js`'s hooks are no-ops unless
  the page installs a sink, so the default connect path is unchanged.
- `provisioner/link-health.js` — pure decisions behind the bounded-link
  safety guards: `shouldSuspectReenumeration` (zero bytes AND zero frames
  for the whole detection window, never while merely idle) and
  `describeLinkSilence` (the "nothing at all arrived" vs "a boot banner
  arrived but no frame did" wording). Host-tested
  (`provisioner/link-health.test.mjs`);
  `provisioner/session.link-health.test.mjs` covers the transport side: a
  never-settling `read()` rejects within its bound, total silence stops
  retrying instead of churning the port, failed connects reap what they
  claimed, and `disconnect()` is idempotent.

  Diagnostic mode for connect-wedge evidence (a developer switch, not a
  product feature): serve `site/` over `python3 -m http.server 8000`, open
  `http://localhost:8000/provisioner.html#diagnostic_log`, and click Connect
  (Web Serial needs a secure context; `http://localhost` qualifies, `file://`
  does not). The exact fragment `#diagnostic_log` is the only trigger; it is
  read once at page load, so editing the hash while the page is open does
  nothing until reload (deliberate: no half-applied panel/handler state).
  There is no `?diag=1` query parameter and no in-page enable control, and
  with the flag off the page creates no diagnostic DOM at all. The log records
  every received chunk as text + hex and every frame sent. It is log-only:
  there are no modem-control or reset actions (a measured `setSignals()`
  experiment did not reset the chip and stalled the write stream — see
  `docs/provisioning-connect-verification-kit.md`). On a detected link failure,
  automatic retries stop and the page closes the port; the status line shows
  the cause, and recovery is unplug, wait, plug it back in, click Connect once.
  Treat the copied log as private — it can contain exported history text.
- `provisioner/contact-uri.js` — two contact-sharing URI formats. Format A,
  the MeshCore companion contact-add URI construction (`meshcore://contact/
  add?name=&public_key=&type=1`, `buildContactUri`), is byte-for-byte
  hand-ported from `host/src/main.rs`'s `url_encode` + URI-construction
  logic. Format B, `cardToUri`, renders the device's signed self-advert card
  (`codec.js`'s `decodeRspAdvert` output) as a `meshcore://<lowercase-hex>`
  URI — a byte-for-byte hand port of `protocol::advert::card_to_uri` — which
  is the exact string `meshcore-cli import-contact <URI>` expects. Format B
  can only come from the device itself over Web Serial (the signature needs
  the device's Ed25519 private key, which never leaves it); this module
  never synthesizes one. Pulled out of `provisioner.js` into its own
  DOM-free module specifically so it's testable under plain `node` —
  `provisioner/contact-uri.test.mjs` checks `buildContactUri` against the
  exact same fixtures as `host/src/main.rs`'s own `#[cfg(test)]` module, and
  `cardToUri` against the same fixture `protocol/src/advert.rs`'s own test
  uses, run by `pages-check.yml`'s `check` job.
- `provisioner/validation.js` — input validation for the M2 write forms:
  contact-pubkey and channel-secret hex-length checks (mirroring
  `host/src/main.rs`'s `parse_32bytes_hex`/`parse_channel_secret_hex`,
  including the 128-bit secret's zero-pad-to-32-bytes behavior), the
  device-name byte-length check (mirroring the `Cmd::Identity` `--set-name`
  check), and `validatePin` (a ≤`MAX_PIN_LEN` byte check that deliberately
  never returns the PIN itself). DOM-free like `contact-uri.js`, so it's
  testable under plain `node` via `provisioner/validation.test.mjs`, run by
  `pages-check.yml`'s `check` job.
- `provisioner/history-format.js` — the DOM-free port of
  `host/src/history_format.rs`: renders exported history entries into the
  same fixed-width `idx  timestamp  type  dir  from  text` transcript the CLI
  prints, so a browser-downloaded transcript reads identically. It only
  *formats* entries (which carry private message text) — it never logs,
  persists, or transmits them. Tested via `provisioner/history-format.test.mjs`
  (column-alignment invariant, TZ pinned to UTC for deterministic
  timestamps), run by `pages-check.yml`'s `check` job.
- `provisioner.html` + `provisioner.js` — the provisioner page itself:
  connect over Web Serial (mirrors `flash.html`'s Chrome/Edge + HTTPS
  guidance and unsupported-browser fallback), then render status/identity
  (via `session.js`) and BOTH contact-sharing formats (via `contact-uri.js`),
  exactly mirroring the host CLI's `identity` command: **Format A**, a
  MeshCore companion-app QR, rendered by the `qrcode` npm package (pure JS, no
  WASM) — vendored locally at `vendor/qrcode.js` rather than CDN-imported,
  because this is the one page on the site that handles secrets (channel
  secret, admin PIN, room guest password); see that file's own header and
  `vendor/qrcode-LICENSE.txt` for provenance/license (`flash.html`'s
  `esptool-js` dependency is vendored the same way, at `vendor/esptool-js.js`
  — see the `flash.html` bullet above); and **Format B**, the device's signed self-advert card
  fetched fresh over Web Serial every read (`session.queryAdvert()`) and
  rendered as a copyable `meshcore://<hex>` string (`cardToUri`) for
  `meshcore-cli import-contact`. Format B's fetch is non-fatal on failure
  (e.g. older firmware predating `FRAME_QUERY_ADVERT`) — the page degrades to
  "Format A only" rather than losing output it already rendered, matching the
  host CLI's own non-fatal `identity` degrade. The full URI string (217-279
  chars) is placed in a plain text node, never CSS-truncated, with an
  explicit "Copy" button (`navigator.clipboard.writeText`) as the primary
  copy affordance — the campaign guard applies here too: the browser
  **cannot** synthesize a Format B card itself (the signature needs the
  device's Ed25519 private key), so it is always sourced fresh from the
  device, never generated client-side. M2 adds the
  non-sensitive provisioning **writes**: contact/channel list + add/remove
  (with a client-side `crypto.getRandomValues` channel-secret generator —
  generated secrets never leave the browser), notification defaults,
  device-name set, and commit (mirroring the CLI's operator notes —
  reboot-to-apply-to-the-live-mesh for new contacts, first-boot-commit-reboots
  for commit). Existing contacts/channels/rooms can be edited in place
  (telemetry toggle + inline name edit; channel rename-by-secret form; room
  inline rename) without remove/re-add; a contact telemetry toggle applies to
  the live policy gate immediately on a provisioned device. Channel deletion
  and rename need the exact secret (not just the list view's 1-byte hash), so
  they have their own forms rather than per-row buttons.
  M2's sensitive-data mission adds three more sections, each upholding the
  ADR-0007 client-side security model: a **masked admin-PIN** field (sent to
  the device then cleared from the DOM, never in URL/storage/console); a
  two-step **history export** (read into memory, then written to disk only on
  an explicit "Download transcript" click — the transcript holds private
  message text and is never auto-downloaded, transmitted, or logged); and a
  triple-gated **clear-history** (reveal → acknowledgement checkbox → native
  `confirm()` dialog) that surfaces the CLI's reboot-to-refresh note.
  `meshcadet-room-web-provisioner` mirrors the room-server provisioning path
  (already proven end-to-end through the host CLI) into a **Room servers**
  section: list/add/remove a room-server contact (`session.js`'s `listRooms`/
  `addRoom`/`delRoom`, against the room frames `codec.js` already carries)
  and a per-room `meshcore://contact/add?...&type=3` QR/URI
  (`contact-uri.js`'s `buildRoomUri`) — byte-identical in shape to the
  identity QR's Format A except `type=3`, per ADR-0002 §7. The room's guest
  password gets the same hygiene discipline as the admin PIN above (send,
  then clear from the DOM immediately, never logged/stored/URL-embedded,
  scrubbed again on disconnect) plus its own explicit test coverage
  (`session.smoke.test.mjs`'s room scenarios; `guest-password-hygiene.test.mjs`
  for the storage/console/URL/autofill invariants specifically) — see that
  test file's own header for why it's split from `session.smoke.test.mjs`.
  A **Backup & restore device config** section exports the complete device
  configuration as an unencrypted `.mcbk` bearer-secret file (channel
  secrets, room guest passwords, admin PIN, lock PIN) and restores one with
  local validation, an explicit warning/acknowledgement plus native
  `confirm()`, chunked import progress, best-effort ABORT on failure, and a
  reboot/reconnect success message. The panel permanently states the identity
  seed/private key is NOT included and history is NOT included/cleared;
  export shows only a non-secret summary before an explicit Download button
  (no auto-download), imports warn on source-pubkey mismatch (device keeps
  its own identity), the raw byte buffers are zeroed on cancel/disconnect,
  and the developer diagnostics log redacts secret-bearing config transfer
  chunks to byte counts (`session.config-backup.test.mjs` covers the
  fake-port export/import/chunk/retry/ABORT/commit-disconnect/redaction
  paths; `config-backup.test.mjs` covers format/validation/UI/CSP hygiene).
  See ADR-0020.
  The `meshcadet-screen-lock` campaign's web child adds a **Screen lock**
  section: a masked, `inputmode="numeric"` 4-digit lock-PIN field
  (`session.js`'s `setLockPin`, sent then cleared from the DOM — the field's
  own `autocomplete="off"` is set on both the `<input>` and its enclosing
  `<form>`, since a browser can still offer to save/autofill a password field
  whose form lacks the attribute even when the input has it) plus
  enable/timeout controls (`setLockConfig`, `validateLockTimeout` enforcing
  the same `15..=3600` bound as the firmware decode path and the host CLI).
  This is the **fourth** secret-carrying handler on the page and, per
  `checklists/meshcadet-browser-secret-handler-hygiene.md`'s third-copy
  trigger, it reuses the shared helper below rather than hand-copying a
  fifth ~350-line hygiene test file. The lock PIN is **distinct from the
  admin PIN** field above — setting one never changes the other, and neither
  unlocks what the other gates (see `README.md`'s screen-lock section for
  why).
  `guest-password-hygiene.test.mjs`, `admin-pin-hygiene.test.mjs`,
  `channel-secret-hygiene.test.mjs`, and `lock-pin-hygiene.test.mjs` (one per
  secret-carrying field this page handles) share their fixture/assertion
  logic — a fake Web Serial port, hostile `localStorage`/`sessionStorage`
  traps, a console spy, the never-captured-in-console-output check, a
  brace-balance function-body extractor, and an exit-path clear-count
  counter — via `provisioner/secret-hygiene-test-helpers.mjs`, extracted once
  a third hand-duplicated copy of that logic crossed the project's own N=3
  dedup-or-extract threshold. `provisioner/secret-hygiene-coverage.test.mjs`
  is the mechanized counterpart: it enumerates every `type="password"`
  `<input>` in this file's shipped source text and asserts each one's `id`
  is covered by at least one `*-hygiene.test.mjs`, so a future new secret
  field fails CI immediately instead of waiting for a security audit to
  notice it has no hygiene test — see that test file's own header. All are
  run by `pages-check.yml`'s `check` job (each hygiene/coverage test file
  gets its own explicit `run:` step — the workflow does not glob for them).
- `vendor/` — third-party browser code vendored (fetched, reviewed, and
  committed) rather than CDN-imported, so that no page on this site loads a
  third-party script origin at all — the security bar `provisioner.html`
  first established (it's the one page that handles secrets — see its
  Content-Security-Policy meta tag and `provisioner.js`'s own header)
  extended to `flash.html` too, since a compromised CDN there yields total
  device compromise, not just a broken page (meshcadet-flasher-cdn-import-
  unpinned-integrity). Two entries: `qrcode.js` (used by `provisioner.js` —
  see its own header for provenance/upgrade instructions and
  `qrcode-LICENSE.txt` for the MIT license texts it carries) and
  `esptool-js.js` (used by `flash.js` — see its own header for provenance/
  upgrade instructions and `esptool-js-LICENSE.txt` for the Apache-2.0/MIT
  license texts it carries).
- `styles.css` — one stylesheet, no build step. Color tokens at the top
  mirror `firmware/src/ui/theme.slint`'s `Theme` global 1:1, so the site and
  the on-device UI read as the same product. Keep them in sync if the
  firmware palette changes.
- `assets/` — pixel-art motifs copied from `firmware/assets/space/`
  (project-owned, GPLv3, reproducibly generated by
  `firmware/generate_assets.py`). Reuse assets from there rather than adding
  new art when possible, to keep the visual identity consistent.
  `assets/screenshot-{splash,contacts,groups,messages,compose}.png` are a
  different kind of generated asset: 320x240 host-sim renders of the REAL
  production screens (`firmware/src/ui/screens/{splash,contact_list,
  message_view,compose}.rs`'s markup, mounted verbatim — the contact-list rows,
  message bubbles and header bands come from the shared
  `firmware/src/ui/{contact_row,message_bubble,status_bar}.slint` components,
  the same files the real screens import),
  seeded with
  tasteful sample data, produced by `ui_sim`'s render rigs — `splash_promo`,
  `contact_list_promo` (rendered twice, via `contact_list_promo_render` for
  the Contacts tab and `groups_promo_render` for the Groups tab — the latter
  seeded with a mixed channel + room-server list so the read-only room entry
  and its `is_room` avatar-color distinction show up on the landing page,
  not just in tests), `message_view_promo`, and `compose_promo` — same
  "checked-in, build-reproducible" convention as `docs/renders/` (see
  `ui_sim/README.md`). Regenerate any one with `cargo run -p ui_sim --bin
  <name>_promo_render` (`contact_list_promo_render`, `groups_promo_render`,
  `message_view_promo_render`, `compose_promo_render`, or
  `splash_promo_render`) after a markup, theme, or seed-data change.
  `assets/heltec-*.png` are the Heltec V4 gallery's images: byte-for-byte
  **copies** of the review renders committed under `docs/renders/`, not a
  second render path — seven portrait 240x320 compositions
  (`heltec-splash`, `-unprovisioned`, `-message-view`, `-admin-menu`,
  `-gps-status`, `-lock`, `-pin-entry`, from
  `docs/renders/portrait-screens/`) plus the landscape Compose frame with
  its on-screen keyboard (`heltec-compose-osk`, from
  `docs/renders/compose-heltec-osk.png`). GitHub Pages deploys only `site/`,
  so the files have to live here; after regenerating an original with
  `cargo run -p ui_sim --bin portrait_capture -- <screen>` or
  `MESHCADET_WRITE_RENDER=1 cargo test -p ui_sim --test compose_heltec_osk`,
  re-copy it to the matching `assets/heltec-*.png` name.
  Two provenance facts these images carry, so a future edit cannot quietly
  invent them:

  - **The version line on every splash asset is the workspace release
    version** — `v` + `ui_sim`'s inherited `Cargo.toml` version (`v0.12.0`
    at the time of writing), which is the one value the boot path really
    prints: `release.yml` sets `MESHCADET_RELEASE_VERSION` to the `vX.Y.Z`
    tag and `firmware/build.rs` emits it verbatim. All three splash
    generators (`splash_promo_render`, `portrait_capture`, and
    `splash_lineart_render`, which overrides its rig's pinned markup
    default) pass `concat!("v", env!("CARGO_PKG_VERSION"))`. No literal, and
    never a commit hash — a render is not a build, so it has no short SHA to
    show. `cargo test -p ui_sim` fails via
    `ui_sim/src/asset_guard.rs` (`tests/site_asset_splash_{landscape,
    portrait,lineart}.rs`) as soon as one of those committed PNGs stops
    showing the workspace version, which is also what catches the plain
    staleness case after a release bump.
  - **There is no emoji-picker image on either board, deliberately.** The
    only picker render in the repo is
    `docs/renders/compose-heltec-picker-probe-synthetic.png` (from
    `ui_sim/tests/compose_heltec_picker.rs`), whose grid cells are
    deterministic colour swatches standing in for the firmware's
    Noto colour atlas — that atlas pipeline is `firmware/`-build only, so the
    host cannot draw the real cells. It is a layout probe, NOT a
    user-facing screenshot: do not copy it into `assets/`. A picker figure
    needs a real device capture (Heltec landscape 320x240, compose with the
    😀 toggle armed and the six category tabs over the Noto cells; and the
    T-Deck equivalent 320x240) before it can be added to the gallery.
- `firmware/` — **not checked in.** Populated at deploy time by
  `.github/workflows/pages-deploy.yml`, which mirrors each recent GitHub
  Release's `manifest.json` + merged firmware image into
  `firmware/<tag>/` so `flash.html` can fetch them same-origin. Empty (and
  absent) in a fresh checkout and in local preview — `flash.html`'s version
  dropdown will list releases (that part is a live GitHub API call) but
  installing will 404 locally unless you mirror a release's assets in by
  hand first.

## Conventions

- **No leading-slash paths.** This is a *project* Pages site
  (`/meshcadet/...`), not a root site — every asset/stylesheet reference must
  be relative (`assets/foo.png`, not `/assets/foo.png`) or it 404s in
  production while still working locally from `file://`.
- **The absolute production origin is hardcoded in exactly 10 places in
  `site/`**: nine `canonical`/`og:url`/`og:image` lines across `index.html`,
  `flash.html`, and `provisioner.html`, plus `SITE_ORIGIN` in
  `meta.test.mjs`. Moving to a custom domain means editing all ten and adding
  `site/CNAME`; find them all with `grep -rn 'jagoda\.github\.io' site
  --include='*.html' --include='*.mjs'`. The root `README.md` "Project website"
  link also points at it; `docs/adr/0006-web-flasher.md` mentions it in a dated
  historical record — leave that one as written.
- **No build step, on purpose.** Plain HTML/CSS keeps this deployable by a
  two-step Actions job (`upload-pages-artifact` + `deploy-pages`) with zero
  toolchain. If this grows enough to need templating, revisit — but a static
  landing page doesn't.
- **Config backup files are unencrypted bearer secrets** (channel secrets,
  room guest passwords, admin PIN, lock PIN). The backup panel never
  auto-downloads, never logs or places backup bytes in `localStorage`/
  `sessionStorage`/URL/console, scrubs pending byte buffers on cancel and
  disconnect, and only renders non-secret summaries; the identity seed/
  private key and conversation history are excluded. See ADR-0020.

- **Every page carries a Content-Security-Policy `<meta>` tag** (GitHub Pages
  can't set response headers, so this is the only enforcement mechanism
  available — meshcadet-channel-secret-leak-security-audit finding B3). Each
  page's policy is scoped to what it actually loads, not copy-pasted:
  `index.html` has no script and no fetch of its own, so it's `default-src
  'self'` and nothing more; `flash.html` fetches `api.github.com` +
  same-origin `firmware/`, so it adds `connect-src 'self'
  https://api.github.com` on top of the same `default-src 'self'` baseline —
  its `esptool-js` dependency is vendored (`vendor/esptool-js.js`, not
  CDN-imported — see the `flash.html` + `flash.js` bullet above and
  meshcadet-flasher-cdn-import-unpinned-integrity), so `script-src` needs no
  override; `provisioner.html` is the one page that handles secrets and,
  after `vendor/qrcode.js` above, loads no third-party script and issues no
  fetch of any kind, so it adds `connect-src 'none'` — the tightest policy on
  the site, on the page that most needs it. If you add a new page or a new
  external resource to an existing one, update that page's policy to match
  rather than loosening it site-wide — `csp.test.mjs` (run by
  `pages-check.yml`'s `check` job) statically asserts each existing page's
  exact `default-src`/`connect-src` policy, plus — enumerated across every
  `site/*.html` and every JS file reachable from each page's `<script
  type="module">` entry point, not hand-listed per page/script — that no
  page's `script-src` (or `default-src` fallback) ever allows a third-party
  origin and no reachable local JS file ever imports an absolute
  `http(s)://` URL, so a silent regression (or a fresh CDN import into a new
  page or script) fails CI automatically rather than shipping.

## Local preview

```sh
cd site
python3 -m http.server 8000
# open http://localhost:8000/
```
