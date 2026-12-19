# Security Policy

MeshCadet is radio-facing firmware for a deliberately-limited communication
device. This
document describes the threat model, documents known limitations up front
(so they're found here, not "discovered" by someone else), and explains how
to report a vulnerability.

## Reporting a vulnerability

**Do not open a public GitHub issue for a security vulnerability.**

Email **jeff@jagoda.me** with a description of the issue, steps to reproduce,
and its potential impact. Please include "MeshCadet security" in the subject
line.

Reports are read on a **best-effort, discretionary basis**. Please understand
what this reporting channel is and is not:

- **No guarantee of acknowledgment, response, investigation, or fix, and no
  timeline of any kind.** Providing this email address is a courtesy to enable
  responsible disclosure; it is **not** a commitment to reply, to triage, to
  investigate, or to remediate any report, and there is **no** service-level
  agreement, response-time target, or support obligation, express or implied.
  The author may act on a report, or not, at their sole discretion.
- If you do plan public disclosure, giving advance notice is appreciated as a
  courtesy, but nothing here obligates the author to act within any window
  before you disclose.
- This is a small, independently maintained, volunteer project — there is no
  bug bounty. Reporters may, at the author's discretion and with permission,
  be credited if and when a related change is released.

## Threat model

### Assets being protected

- The confidentiality of message content (DMs and channel messages) in
  transit over the mesh.
- The integrity/authenticity of messages, so the device only receives messages
  that actually came from an allowlisted contact or channel.
- The allowlist policy itself. The **design goal** is that unapproved
  contacts cannot reach the device and that the device is not
  addable by strangers on the mesh. This is the objective the
  allowlist policy is built toward — it is a best-effort risk-reduction goal,
  **not a guarantee**; see the [Disclaimer](#disclaimer--no-warranty-and-no-guarantee-of-safety)
  below. **The "not discoverable" half of this goal does not hold once a
  `role=room` contact is provisioned** — see "Known limitations" below.

### Trust boundaries

- **The admin, via physical USB possession, is fully trusted.** Provisioning
  (adding contacts/channels, setting the PIN, changing notification
  defaults) requires a USB-serial connection to the device — see
  [ADR-0001 §4](docs/adr/0001-charter.md). There is no remote/wireless
  provisioning path. Anyone with physical USB access to an unlocked device
  and the host CLI has full admin authority over it; this is a deliberate
  design choice (a lost/stolen device is a physical-security problem, not a
  remote one), not an oversight.
- **The mesh itself is untrusted.** MeshCadet assumes any node on the air —
  allowlisted or not — may be hostile, and relies on MeshCore's own
  cryptography (Ed25519 identity, ECDH-derived shared secrets, AES-128 +
  HMAC-SHA256) plus MeshCadet's allowlist policy for protection. See
  [ADR-0001 §1](docs/adr/0001-charter.md) for the exact primitives, which are
  fixed by the need for byte-exact interop with MeshCore (v1.15, with the
  current v1.18.0 target, released 2026-10-15; its on-air framing, constants
  and codecs are byte-identical to v1.17.1 — see ADR-0001 §1) — this project
  cannot unilaterally change them without breaking interop.
- **Non-allowlisted traffic is silently dropped**, by design: DMs and
  telemetry requests from unknown senders get no ACK and no reply, so a
  scanning adversary cannot distinguish "device offline" from "you're not on
  the allowlist" (see ADR-0001 §2).

### Out of scope

- Attacks that require compromising the admin's own device/credentials, or
  attacks on the physical security of the device itself (see "Known
  limitations" below for what physical possession of the device grants).
- Vulnerabilities in the upstream MeshCore protocol or in third-party
  dependencies — please report those to the respective upstream project
  ([MeshCore](https://github.com/meshcore-dev/MeshCore),
  [RadioLib](https://github.com/jgromes/RadioLib), etc.), though a report
  here noting that MeshCadet inherits the issue is also welcome so it can be
  tracked and addressed on this project's side.

## Known limitations

These are accepted, documented trade-offs — not surprises for anyone
auditing this codebase:

- **No at-rest encryption.** Provisioned identity keys, contact/channel
  configuration, and message history are stored unencrypted in device flash
  (no flash encryption, no secure boot). A device that is lost or stolen
  should be treated as having disclosed everything provisioned on it;
  mitigation is operational — rotate the affected channel keys / re-register
  contacts on the rest of the mesh. See
  [ADR-0001, "Consequences"](docs/adr/0001-charter.md).
- **Config backups are unencrypted bearer secrets.** The `.mcbk` export
  produced by `meshcadet export-config` or the web provisioner contains
  channel secrets, room guest passwords, admin PIN, and screen-lock PIN in
  plaintext (plus contacts, names, region, and runtime settings). Anyone who
  obtains the file can use those secrets; store and transfer it accordingly
  (the host CLI writes it mode 0600 and the web panel never auto-downloads or
  logs it). The backup deliberately **excludes the Ed25519 identity
  seed/private key** — only the public key appears as informational source
  metadata — and excludes message history, learned room session state,
  replay/advert/battery/GPS state, and radio preset. Restoring a backup
  replaces the whole configuration but leaves the device's own identity seed
  and history untouched. See [ADR-0020](docs/adr/0020-device-config-backup.md).
- **No PIN attempt lockout.** The on-device admin-menu PIN check
  (`firmware/src/pin_menu.rs`) is a constant-time comparison (protects
  against timing side-channels) but does not rate-limit or lock out repeated
  incorrect attempts. Brute-forcing a short PIN via the on-screen keypad is
  slow but not formally prevented.
- **Inherited protocol-level limitation: AES-128-ECB.** MeshCore (v1.15,
  byte-exact-ported; the current v1.18.0 target is unchanged here — see
  ADR-0001 §1) encrypts DM/channel payloads with AES-128 in **ECB mode**, not
  a mode with a per-message nonce/IV (see
  [ADR-0001 §1](docs/adr/0001-charter.md), "Discrepancy on record"). ECB
  leaks whether two ciphertext blocks encode identical plaintext. This is a
  property of the MeshCore wire protocol itself, not a MeshCadet-specific
  weakness, and MeshCadet cannot change it without breaking interop with the
  rest of the mesh.
- **Inherited protocol-level limitation: 2-byte truncated HMAC.** The same
  Encrypt-then-MAC integrity check (ADR-0001 §1) truncates its HMAC-SHA256
  tag to **2 bytes**, so a forged/random MAC is accepted 1 time in 65536.
  An accepted frame reaches `handle_dm`'s unconditional per-known-contact
  ACK (`firmware/src/main.rs:3506`) regardless of whether the plaintext it
  decrypts to makes sense, so ~2^16 forged frames (~3.3 hours of continuous
  SF7 transmission) is enough to elicit at least one ACK — a presence
  oracle ("is a device with this contact's shared secret currently
  listening and powered on") that needs **no prior packet capture and no
  allowlist membership**, only knowledge of an allowlisted contact's
  identity (itself leaked by the room-login gap above, or by ordinary
  social/physical exposure of a contact's pubkey). This is a property of
  the MeshCore wire protocol's fixed 2-byte MAC truncation, not a
  MeshCadet-specific weakness, and MeshCadet cannot widen it without
  breaking interop. *Consider, as a future mitigation (not yet
  implemented): per-`src_hash` ACK rate limiting, so a forgery sweep cannot
  harvest ACKs faster than a legitimate, occasional DM would.*
- **Room contacts leak the device's own identity pubkey in the clear.**
  Once an admin provisions a `role=room` contact (ADR-0001 §2, "Qualified
  2026-08-01"), MeshCadet's room login (`encode_anon_req_login`,
  `protocol/src/room.rs:174`) must carry the device's full 32-byte Ed25519
  identity pubkey outside the ciphertext — the room server has no prior
  session to address the client by hash, so the protocol gives it no other
  way to identify the sender. That frame is flood-routed mesh-wide at boot
  and on every reflood tick, so any node on the mesh can read the device's
  identity pubkey without holding the room's guest password or being on
  the device's allowlist. This qualifies (does not retract) the "not
  discoverable" design goal above: it holds until the first room contact
  is provisioned, and does not hold afterward. It does **not** affect the
  "not addable" half — leaking the identity pubkey does not let a stranger
  get added as a contact; the allowlist gate is untouched. This is
  protocol-mandated (MeshCore's `ANON_REQ` login framing) and not fixable
  without breaking room-login interop. *Consider, as a future mitigation
  (not yet implemented): surfacing this trade-off in the host CLI's
  `add-room` provisioning output, so an admin adding a room contact sees
  the discoverability cost at the moment they accept it.*
- **Group/channel message sender names are unverified.** MeshCore's
  `GRP_TXT` payload carries no sender signature — the plaintext is just
  `"<name>: <msg>"`, and `<name>` is whatever the sending device chose to
  put there. Any holder of a channel's shared secret can encrypt a frame
  claiming to be any other member by name; there is no cryptographic
  binding between the claimed name and the sender's identity key.
  MeshCadet renders the full string as received (`handle_grp_txt` →
  `UiEvent::IncomingGroupMsg`, `firmware/src/main.rs`), exactly as the
  MeshCore companion does, with no name-vs-identity verification. This is
  a pre-existing property of the MeshCore group-channel wire protocol —
  documented plainly upstream (MeshCore `docs/payloads.md`, "Group text
  message" section) as of v1.17 — not a MeshCadet-specific weakness or a
  v1.17 regression, and not fixable without breaking channel interop.
  Newly disclosed here 2026-08-22 as part of v1.17 currency review; assume
  a channel-key holder can impersonate any name on that channel.
- **Physical USB possession is the sole provisioning authentication
  factor.** By design (see "Trust boundaries" above) — there is no
  secondary factor (password, hardware key, etc.) gating the host CLI's
  provisioning commands beyond having a cable plugged into the device.
- **No forward secrecy beyond what MeshCore itself provides.** Channel and
  DM key material is long-lived once provisioned; compromise of a channel
  secret compromises all messages encrypted under it, past and future, until
  it is rotated.
- **Inbound DM replay guard is bounded, not absolute.** Each allowlisted
  contact gets a persisted high-water timestamp mark plus a 16-entry ring of
  recently-accepted content fingerprints (`firmware-core/src/inbound_replay.rs`),
  closing the two previously-open windows (a global 128-slot RAM-only dedup
  ring that any device reboot cleared, and that any 128 intervening frames —
  including unrelated flood-relay noise — aged out). A captured DM can still
  be successfully replayed if **more than 16 further messages from that exact
  same contact** are accepted in between the capture and the replay attempt —
  the wire protocol has no per-message nonce/freshness proof (see the
  AES-128-ECB limitation above), so a bounded content-fingerprint window is
  the best available guarantee without risking false lockouts of a contact
  whose own device reboots (see that module's doc for why an unconditional
  `ts <= last_ts` reject is unsafe).

None of the example values in this repository's documentation, tests, or
source are real cryptographic material — provisioning examples in the
[README](README.md) use placeholder `<HEX64>` values, and in-tree test
fixtures use obvious dummy keys (e.g. `[0x6Du8; 32]` — `'m'` repeated, an
intentionally-recognizable non-random test constant, see
`protocol/src/codec.rs`), never real device identities, peer public keys, or
channel secrets. The `hil_keys.example.rs` template's committed placeholder
seed is an explicit all-zero non-identity (`[0u8; 32]`).

## Versions and maintenance

This project has **no** formal release, support, or maintenance cadence, and
none is promised. The author is under **no obligation** to investigate, fix,
patch, update, maintain, or support any version of MeshCadet, whether the
current default branch or any past or future revision. There is **no**
supported-version list and **no** guarantee that any security issue — known or
unknown — will ever be addressed. Any fix that does happen lands on the default
branch at the author's sole discretion; there is no maintained older-version
branch, and no backports are promised.

## Disclaimer — no warranty and no guarantee of safety

**MeshCadet is provided "AS IS" and "AS AVAILABLE", with all faults and
without warranty of any kind.** This applies with full force to everything in
this security document: the threat model, the asset list, and the known
limitations describe *design intent and best-effort risk reduction*, **not**
guarantees.

- **No warranty.** To the maximum extent permitted by applicable law, the
  author and contributors disclaim **all** warranties, express or implied,
  including the implied warranties of merchantability, fitness for a particular
  purpose, title, and non-infringement, and **specifically** any warranty of
  safety, security, reliability, or suitability for any particular use.
- **No guarantee of safety or security.** Nothing in this project guarantees
  that any policy or security feature — the allowlist, silent drop of
  non-allowlisted traffic, the PIN gate, the crypto, or any other measure —
  works, is effective, is free of defects, or protects any person or any data.
  The software may contain defects and **may fail**. A documented threat model
  does not mean the device is safe.
- **You assume all risk.** By downloading, building, flashing, using,
  conveying, or modifying MeshCadet, you assume **all risk** arising from that
  decision.
- **No support obligation.** As stated under "Versions and maintenance" above,
  there is no obligation to acknowledge reports, investigate, patch, update,
  maintain, or support any version, and no service-level commitment of any
  kind.
- **No liability.** To the maximum extent permitted by applicable law, in no
  event will the author or any contributor be liable for any damages, injury,
  harm, or loss of any kind arising out of or in connection with MeshCadet or
  its use.
- **Indemnification.** By using, conveying, or modifying MeshCadet, you agree
  to indemnify, defend, and hold harmless the author and all contributors from
  and against any and all claims, demands, damages, losses, liabilities, costs,
  and expenses (including reasonable legal fees) arising out of or related to
  your use, conveyance, or modification of the software.
- **RF / regulatory compliance.** This firmware transmits on LoRa in the
  ISM band. **You are solely responsible for operating this device in
  compliance with the RF regulations of your jurisdiction** (e.g. FCC Part 15
  / CE / regional ISM-band duty-cycle and spectrum rules), including
  frequency, power, and duty-cycle limits. The author and contributors make no
  representation that any particular configuration or build is compliant with
  any regulatory regime.

MeshCadet is licensed under **GPLv3**; its sections 15 and 16 already disclaim
warranty and limit liability, and the assumption-of-risk and indemnification
terms here are offered as **additional terms under GPLv3 section 7** (which
permits supplementing the license with further warranty/liability disclaimers
and an indemnification requirement). They are meant to be read consistently
with — not in contradiction of — the license; the controlling text is in
[`LICENSE`](LICENSE). See also the
[Disclaimer in the README](README.md#-disclaimer--no-warranty-no-guarantee-of-safety-use-at-your-own-risk).
