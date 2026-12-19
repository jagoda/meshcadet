# MeshCadet

🌐 **[Project website](https://jagoda.github.io/meshcadet/)**

A polished, deliberately-limited **MeshCore-interop firmware** for the
**LilyGo T-Deck Plus** and the **Heltec WiFi LoRa 32 V4 R2 + TFT kit**,
written in Rust (esp-idf / std, ESP32-S3 / Xtensa).

MeshCadet speaks [MeshCore](https://github.com/meshcore-dev/MeshCore)
byte-exact on the air and interoperates with an existing MeshCore mesh,
while layering a deliberately constrained policy on top: allowlist-only contacts,
no advertising or discovery, pull-only telemetry, and a curated emoji set. All of
that constrained behavior lives in a policy + UI layer on top of a byte-exact
protocol port, so the device never has to fork or weaken the underlying protocol
to apply those limits. These are deliberate design choices for a controlled,
minimal comms device — not anything the underlying protocol requires. Whether
they suit any given use is for you to decide; see the
[Disclaimer](#-disclaimer--no-warranty-no-guarantee-of-safety-use-at-your-own-risk)
below.

> **Origin.** MeshCadet grew out of wanting a simple, controlled way to stay in
> touch with my kids over a MeshCore mesh.

The full design rationale is recorded in
**[`docs/adr/0001-charter.md`](docs/adr/0001-charter.md)** and the two follow-on
ADRs in [`docs/adr/`](docs/adr/).

## ⚠️ Disclaimer — no warranty, no guarantee of safety, use at your own risk

**Read this before you build, flash, or rely on MeshCadet.**

- **Provided "AS IS" and "AS AVAILABLE", with all faults.** To the maximum
  extent permitted by applicable law, the author and contributors disclaim
  **all** warranties, express or implied, including but not limited to the
  implied warranties of merchantability, fitness for a particular purpose,
  title, and non-infringement, and **specifically** any warranty of safety,
  security, reliability, or suitability for any particular use.
- **No guarantee that any feature works.** The limits documented here —
  allowlist-only contacts, no advertising, pull-only telemetry, the PIN-gated
  admin menu, and the rest — are **best-effort design choices, not
  guarantees.** Nothing in this project guarantees that any feature works, is
  effective, is free of defects, or will prevent any contact, exposure, or
  other risk. The software may contain defects and **may fail**, silently or
  otherwise. A constrained design does not make a device safe.
- **You assume all risk.** By downloading, building, flashing, using,
  conveying, or modifying MeshCadet, you accept **full responsibility** for
  that decision and assume **all risk** arising from it.
- **No support, maintenance, updates, or fixes.** This is an independent,
  volunteer project. The author and contributors have **no obligation** to
  provide support, to maintain the software, to release updates, or to
  investigate, patch, or fix any defect or vulnerability, and make **no**
  service-level commitment of any kind.
- **No liability.** To the maximum extent permitted by applicable law, in no
  event will the author or any contributor be liable for any direct, indirect,
  incidental, special, exemplary, or consequential damages, or for any injury,
  harm, or loss of any kind, arising out of or in connection with MeshCadet or
  its use — even if advised of the possibility of such damages.
- **Indemnification.** By using, conveying, or modifying MeshCadet, you agree
  to indemnify, defend, and hold harmless the author and all contributors from
  and against any and all claims, demands, damages, losses, liabilities,
  costs, and expenses (including reasonable legal fees) arising out of or
  related to your use, conveyance, or modification of the software.
- **RF / regulatory compliance.** This firmware transmits on LoRa in the
  ISM band. **You are solely responsible for operating this device in
  compliance with the RF regulations of your jurisdiction** (e.g. FCC Part 15
  / CE / regional ISM-band duty-cycle and spectrum rules), including
  frequency, power, and duty-cycle limits. The author and contributors make no
  representation that any particular configuration or build is compliant with
  any regulatory regime.

MeshCadet is licensed under **GPLv3**, whose sections 15 and 16 already
disclaim warranty and limit liability. The assumption-of-risk and
indemnification terms above are offered as **additional terms under GPLv3
section 7** — which expressly permits supplementing the license with further
disclaimers of warranty and limitations of liability, and with a requirement
that recipients indemnify the licensor and authors — and are meant to be read
consistently with, not in contradiction of, the license. Where any conflict is
found, the GPLv3 governs the license grant itself. This summary is for readers;
the controlling license text is in [`LICENSE`](LICENSE), and the security
posture is detailed in [`SECURITY.md`](SECURITY.md).

## What it does

- Talks real MeshCore over LoRa (SX1262): DMs, channel messages, ACKs, and
  pull-only location telemetry. Byte-exact against v1.15.0, targeting
  v1.18.0 (released 2026-10-15) with v1.15 back-compat — the on-air framing,
  constants and codecs are byte-identical to v1.17.1; see
  [ADR-0001 §1](docs/adr/0001-charter.md).
- Touch-screen UI (Slint) with two tabs: **Contacts** (direct-message peers)
  and **Groups** — a unified list of provisioned channels and room-server
  connections, visually distinguished — plus a conversation view and a
  composer with a curated `:shortcode:` emoji set.
- Allowlist-only: an admin provisions every contact, channel, and room server
  over USB; the device never auto-discovers or auto-adds anyone, and never
  advertises itself on the mesh.
- On-device PIN-gated admin menu for lightweight runtime toggles, plus a USB
  host CLI for provisioning, PIN reset, and history export.

See [`docs/adr/0001-charter.md`](docs/adr/0001-charter.md) for the complete
behavioral contract.

## Supported boards

MeshCadet runs on two boards from one protocol and policy layer:

| | LilyGo T-Deck Plus | Heltec WiFi LoRa 32 V4 R2 + TFT kit |
|---|---|---|
| Shape and frame | landscape handheld, 320×240 | portrait module, 240×320; Compose is the one landscape screen |
| Text entry | physical QWERTY, plus trackball and touch | touch only, with an on-screen QWERTY |
| Memory | 16 MB flash, 8 MB octal PSRAM | 16 MB flash, 2 MB quad PSRAM |
| Transmit | SX1262 directly, 22 dBm at the antenna | SX1262 driven at 9 dBm into the KCT8103L FEM PA — approximately 22 dBm at the antenna (derived from the FEM's 13 dB gain; not bench-measured) |
| Build | default target (`cargo build`) | `--features board-heltec-v4` plus the quad-PSRAM sdkconfig overlay (`firmware/scripts/build-heltec-v4.sh`) |

The two pin maps disagree about pins that would damage hardware if the
images were mixed up (display SPI onto power-rail and FEM-control pins), so
the images are **not interchangeable**: the build selects one board at
compile time, and the web flasher makes you say which board you are flashing
before it writes anything.

The application is the same on both boards — the MeshCore wire protocol,
allowlist provisioning over USB (host CLI or browser), the
Contacts/Groups/messaging UI, room servers as a guest, pull-only telemetry,
the PIN-gated admin menu, and the screen lock. What differs is how much of it
has been **measured** on real hardware, which is what the caveats below
record.

### Heltec V4: what to expect

- **Battery reporting works on both boards, by different paths.** The T-Deck
  Plus reads its pack through a 2:1 divider on GPIO4; it has no charge-status
  pin, so charging is inferred from voltage, and its transmit path has no
  low-voltage guard. The Heltec V4 reads its pack through a switched
  390 kΩ/100 kΩ divider on GPIO1, enabled by GPIO37 only while sampling, with
  unity calibration by default. Once that reading has settled and the device
  is not on external power, the Heltec V4 blocks transmit below 3.3 V. Neither
  board has a fuel-gauge IC, and a high-resistance cell can still sag under a
  PA pulse, so use a supply that can carry the transmit current.
- **GPS is unverified here.** The shared GPS driver opens the kit's GNSS
  UART pins on the same boot path as the T-Deck Plus, and the portrait
  GPS-status screen exists, but no fix has been measured on this board. Treat its
  output as unproven until it is.
- **No antenna-attached detection.** Nothing in the firmware can tell
  whether an antenna is fitted, so fit one before the first transmit —
  without it the PA dissipates the reflected power.
- **Audible notifications need the kit's optional buzzer module.** The kit
  has no I2S speaker, so the T-Deck Plus's speaker does not apply here — the
  sound comes from Heltec's buzzer module slotted into one of the expansion box's
  five rear bays (passive piezo, ~4 kHz resonance, ≤ 5 mA at 3 V; driven as
  LEDC PWM on the kit's buzzer line at the notification tone frequency, idle
  low). With the module fitted, the audible events match the T-Deck Plus's
  exactly (incoming DM, incoming group message, PIN error, PIN success; the ack and
  telemetry ticks stay muted by default on both boards). **Visual
  notifications do not need it:** with the screen asleep, an incoming message
  pulses the panel's backlight over the black fill, so a unit without the
  module still gives a visible cue. With no module fitted nothing sounds and
  nothing is harmed — the bay's line is a B2B slot, not a load. The firmware
  only drives that line on the TFT-kit variant: a bare Heltec V4 leaves it
  alone.
  **There is no runtime detection.** A bay with no module is electrically
  indistinguishable from a bay whose module is simply not sounding, so the
  firmware cannot tell which case it is looking at — a silent unit looks
  exactly like a muted event. To check the part itself, build the
  `diagnostics` variant (`--features board-heltec-v4,diagnostics`, the same
  build documented under
  [Heltec touch calibration](#heltec-touch-calibration-the-diagnostics-build)):
  it plays one 150 ms ~4 kHz burst on the first UI tick after boot. A fitted,
  working module gives a single short beep; that is the whole test.
- **Transmit is approximately 22 dBm at the antenna, through the FEM — a
  derived figure, not a bench measurement.** The SX1262 is driven at 9 dBm
  into the KCT8103L's PA path; the ~22 dBm figure comes from adding the FEM's
  13 dB gain, a figure not traced to a datasheet in this repository. That
  output has not been measured on this unit, so treat it as nominal. There is
  no bypass on this board, and driving the radio harder instead is exactly the
  overdrive the board table refuses. It is not a higher-power radio.
- **Both boards ship in every release from 0.10.0 on.**
  `firmware/release-container/build.sh` takes the board as an argument
  (`tdeck-plus` or `heltec-v4`) and `.github/workflows/release.yml` runs it
  once per board, publishing `meshcadet-v<version>-<board>-merged.bin` and
  `-app.bin` for each. The web flasher resolves the image for the board you
  select. The current release is always the one at
  [`releases/latest`](https://github.com/jagoda/meshcadet/releases/latest);
  no version number is pinned here.
- **Build it with the R2 overlay or it will refuse to start.** The repo
  default `sdkconfig.defaults` is the T-Deck Plus's 8 MB octal PSRAM
  configuration, which on this quad-PSRAM part drives GPIO33-37 as an octal
  bus (GPIO33 is the panel's MOSI). `build-heltec-v4.sh` applies
  `sdkconfig.heltec-v4.defaults`; the firmware checks the initialised PSRAM
  size at boot and refuses to run the UI on a mismatch.
- **Touch calibration is a separate `diagnostics` build.** The CHSC6x
  calibration instrumentation — the raw→logical transform per event, the
  running raw min/max range, and the long-press summary — compiles only when
  `board-heltec-v4` and `diagnostics` are both enabled, and that combination
  is a compile gate in `firmware/check-all-features.sh`. The exact build +
  flash + monitor command is in
  [Flashing and building → Heltec touch calibration](#heltec-touch-calibration-the-diagnostics-build);
  the numbers several touch claims rest on come from its serial output.

## Room servers (read/post client only)

MeshCadet can join a [MeshCore Room Server](https://github.com/meshcore-dev/MeshCore)
as a **guest** — a shared, always-on channel-like space hosted by someone
else's node — subject to the same allowlist discipline as every other
contact:

- **Acquisition is out-of-band only.** An admin provisions a room server as
  an allowlisted contact — pubkey, display name, and guest password — over
  USB, using the host CLI (`add-room`) or the browser provisioner's **Room
  servers** panel, or by scanning the room's QR/link from a MeshCore
  companion app. There is **no advert and no discovery**: MeshCadet never
  learns about a room server except through one of these explicit,
  admin-driven paths.
- **Login, then sync.** The device logs in with the provisioned guest
  password, drains the server's stored backlog — up to 32 posts — into local
  history, and from then on reads and posts to the room live, the same as
  any other Groups-tab entry.
- **Visually unified, not a new surface.** A room server appears alongside
  true channels in the existing Groups tab (Contacts stays DM-only), tinted
  to distinguish it from a true channel at a glance — no new tab, no
  separate app surface.

**Non-goals.** MeshCadet is a room **client** only:

- No remote administration of a room server — no promoting/demoting guests,
  no server configuration, nothing beyond guest-level read/post.
- No ACL management — permissions on a room are whatever the room server
  itself grants a guest; MeshCadet neither reads nor writes ACL state.
- MeshCadet is **never itself a room server** — it does not host, relay, or
  serve a room to anyone else.

## Screen lock

MeshCadet can lock its touch screen after a configurable idle timeout,
requiring a 4-digit PIN to unlock. Enable/disable and the timeout
(15–3600 s) are settable from all three configuration surfaces: the
on-device admin menu, the [web provisioner](site/README.md), and the host
CLI (`lock-config`, below). The lock PIN itself is settable only from the
web provisioner and the host CLI (`set-lock-pin` / `reset-lock-pin`) — there
is no on-device path to set or change it.

**A lock PIN must exist before the lock can be enabled.** The lock screen
accepts only the lock PIN, and an enable request with no PIN configured is
refused rather than stored: the on-device menu labels the row "set PIN" and
snaps the toggle back, and `lock-config --enable` fails with the device's
`screen-lock PIN not set` error (`set-lock-pin` first). A device that already
booted into the older inconsistent state (lock enabled, no PIN) now boots
**unlocked** and logs a warning instead of presenting an unsatisfiable lock
screen; `lock-config --disable` clears the flag and always works.

- **Two distinct PINs.** The lock PIN is **not** the admin-menu PIN.
  Unlocking the screen never opens the admin menu, and the admin PIN never
  unlocks the screen. This is deliberate: a shared PIN would let anyone who
  can unlock the screen also open the admin menu and disable the lock,
  defeating the point of having one.
- **Casual-access control, not a security boundary.** `admin_server`, the
  thread that handles runtime USB-serial admin frames (including
  `set-lock-pin`/`lock-config`), applies **no PIN gate of any kind** —
  physical USB possession is already the sole authentication factor for the
  admin channel (see [ADR-0001 §4](docs/adr/0001-charter.md)), and
  `reset-lock-pin` exists precisely as the deliberate recovery path for a
  forgotten lock PIN. The practical consequence: **anyone with physical
  access to the device and a USB cable clears the screen lock**, no PIN
  needed. Both the lock PIN and the admin PIN are also stored **in plaintext**
  in device flash, each checked with its own constant-time comparison
  (`pin_menu::verify_pin` for the admin PIN, `lock_store::verify` for the
  lock PIN) — that prevents a timing side-channel, but it is not hashing.
  Treat the screen lock as a deterrent against a casual pickup, not as
  protection against anyone willing to plug in a cable.
- **No emergency / SOS affordance.** Nothing — no emergency contact, no SOS
  send, no panic gesture — is reachable while the screen is locked. This is a
  deliberate ruling, not an oversight: an affordance reachable from a locked
  screen is a bypass by construction, and MeshCadet does not claim to be a
  safety-of-life device (see the [Disclaimer](#-disclaimer--no-warranty-no-guarantee-of-safety-use-at-your-own-risk)
  above).
- **Notifications still fire while locked.** A message received while locked
  still notifies — a chirp where an audible sink exists (the T-Deck Plus's
  speaker, or the Heltec V4 with its optional buzzer module fitted), plus a backlight
  pulse while the screen is asleep — and bumps the lock screen's badge, but
  discloses a **count only** — no sender name, no message preview. An
  in-flight Compose draft survives a lock/unlock cycle, and the device boots
  locked whenever the lock is enabled. Five consecutive wrong PINs trigger an
  escalating backoff (30/60/120/300 s, capped); nothing about a wrong PIN is
  written to flash.

See [`docs/adr/0013-screen-lock-policy-layer.md`](docs/adr/0013-screen-lock-policy-layer.md)
for the full design rationale, and
[`docs/screen-lock-bench-procedure.md`](docs/screen-lock-bench-procedure.md)
for the on-hardware verification procedure.

## Status and known limitations

Functional and interop-tested against real MeshCore hardware for the core
DM / ACK / channel-message / pull-telemetry paths. Before relying on it:

- **No at-rest encryption.** Provisioned identity, contacts, and channel keys
  are stored unencrypted in device flash (no flash encryption / secure boot).
  A lost or stolen device should be treated as having disclosed its keys;
  rotate channels/keys on the rest of the mesh if that happens. See
  [`SECURITY.md`](SECURITY.md) for the full threat model.
- **Single-device project.** MeshCadet has been built and tested one device
  at a time; multi-device fleets are not a tested configuration.
- **CI covers the host-native workspace, fmt/clippy, and a firmware build
  gate — hardware testing stays local.** `.github/workflows/ci.yml` runs
  `cargo test --workspace`, `cargo fmt --all -- --check`, and
  `cargo clippy --workspace --all-targets -- -D warnings` against the
  host-native crates, plus a dedicated job that cross-compiles `firmware/`
  for the `esp` toolchain and runs its `check-all-features.sh` build gate —
  all on every pull request and push to `main`. What CI does **not** cover:
  `firmware/` has no CI-enforced fmt/clippy pass yet, firmware's own
  `#[cfg(test)]` blocks compile but can only execute on real hardware, and
  there is no hardware-in-the-loop CI — functional/interop testing against a
  physical T-Deck Plus is done locally. See
  [`CONTRIBUTING.md`](CONTRIBUTING.md#continuous-integration) for the full
  breakdown and known gaps.

### Interrupt budget: 11/11 lines on core 0, zero spare (both boards)

Both supported boards have **all eleven** of core 0's level-1–3 CPU interrupt
lines (`ESP_INTR_FLAG_LOWMED`, priorities 1, 2 and 3) allocated. A new
peripheral driver that installs an interrupt on that core therefore does not
make the budget tight — it fails, and it fails in whichever driver asks last.
The allocations are order-sensitive, so the symptom lands in an unrelated
subsystem: when the radio's DIO1 GPIO ISR was moved ahead of GNSS bring-up,
UART1 asked twelfth and boot died with
`E intr_alloc: No free interrupt inputs for UART1 interrupt (flags 0xE)`,
`uart_driver_install` returning `ESP_ERR_NOT_FOUND`, and the fatal
`error in run(): ESP_ERR_NOT_FOUND`. That is why DIO1 is armed **lazily, on
its first blocking wait**, rather than in `Radio::init`: UART1 has to get its
line first.

If a feature needs an interrupt on core 0, free one before adding it — the
per-board ledgers in [`docs/interrupt-budget.md`](docs/interrupt-budget.md)
name what holds each line, which allocation is marginal, and what to share.
Core 1 is where the room is (2 of its 12 lines used on the Heltec, 3 on the
T-Deck Plus), at the cost of changing which core a consumer's ISR runs on. The
budget is machine-checked in `firmware-core/src/interrupt_budget.rs`: add the
consumer to the ledger there and `cargo test -p firmware-core --locked` fails
if the plan stops fitting. The kit's piezo buzzer is the counter-example worth
copying: LEDC PWM with `LEDC_INTR_DISABLE` and no fade service, so it takes no
CPU interrupt line at all (the T-Deck Plus's I2S speaker holds one for its DMA
channel).

## Hardware prerequisites

Either supported board (see [Supported boards](#supported-boards) for what
works on each and the honest caveats):

- A **[LilyGo T-Deck Plus](https://github.com/Xinyuan-LilyGO/T-Deck)**
  (ESP32-S3, SX1262 LoRa radio, touch display, physical keyboard, GPS module).
- A **Heltec V4** (ESP32-S3, 2 MB quad PSRAM) with the
  **TFT expansion kit** fitted, and an antenna — the firmware cannot
  check whether one is attached.
- A USB-C cable capable of data transfer (not charge-only) — used both to
  flash the board and to run the host provisioning CLI.
- At least one other MeshCore-speaking node (another MeshCadet, or a stock
  MeshCore device/companion app) to talk to — MeshCadet does not create a mesh
  by itself.

## Repo layout

| Crate | Role | Builds with |
|-------|------|-------------|
| `protocol/` | MeshCore wire port (framing, crypto, codec); byte-exact v1.15, wire-compatible through v1.18.0 (released 2026-10-15); shared | stable, host-native |
| `firmware-core/` | Decoupled, host-testable half of firmware logic (dispatcher, PIN-menu, notifications, GPS/battery/runtime-settings parsing+codecs) — no `esp-idf-*`/Slint dep; also a `path` dep of `firmware/` (see ADR-0005) | stable, host-native |
| `firmware/` | Device app for both board targets (radio, GPS, UI, storage, admin menu) | `esp` toolchain, `xtensa-esp32s3-espidf` |
| `host/` | Admin CLI (`meshcadet`): USB provisioning, history export, PIN reset | stable, host-native |
| `xtask/` | Host-side glyph-coverage verification harness | stable, host-native |
| `ui_sim/` | Host-sim render rig for the Slint image-asset pipeline + shared motif library (see `ui_sim/README.md`) | stable, host-native |
| `ui_perf/` | Host-native UI performance measurement harness (see `ui_perf/README.md`) | stable, host-native |

The firmware crate is a **detached** Cargo workspace (it declares its own
`[workspace]` table) so it can cross-compile for ESP32-S3/Xtensa without
pulling the `esp` toolchain into the root workspace's `cargo build`/`cargo
test`. Toolchain layout is recorded in [ADR-0001](docs/adr/0001-charter.md).

## Building from a fresh clone

### 1. Host-native crates (`protocol`, `firmware-core`, `host`, `xtask`, `ui_sim`, `ui_perf`)

These build and test on stable Rust with no special toolchain:

```sh
git clone <this-repo-url>
cd meshcadet
cargo test --workspace
```

`rust-toolchain.toml` at the repo root pins stable Rust automatically via
`rustup`; no manual toolchain step is needed for this part.

### 2. Firmware (flashing a device)

The firmware crate cross-compiles for `xtensa-esp32s3-espidf` and needs the
Espressif Rust toolchain plus a couple of small helper tools.

The firmware build also generates its bundled emoji font at build time
(`firmware/build.rs`), which requires some native, non-Rust prerequisites: a C
compiler, `pkg-config`, the FreeType development headers, and the DejaVu Sans
system font. On Debian/Ubuntu:

```sh
sudo apt install build-essential pkg-config libfreetype6-dev fonts-dejavu-core
```

On other distros, install the equivalent packages for a C toolchain,
`pkg-config`, FreeType's development headers (`freetype2` `pkg-config`
module), and a DejaVu Sans TTF available at
`/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf`.

```sh
# One-time toolchain setup
cargo install espup --locked
espup install
# Source the ESP environment in every NEW shell before building firmware:
. "$HOME/export-esp.sh"

# Tools the firmware build/flash needs
cargo install ldproxy espflash --locked
```

`firmware/rust-toolchain.toml` pins the `esp` channel automatically once
`espup install` has installed it, so `rustup` selects it whenever your working
directory is inside `firmware/`.

Then, with the T-Deck Plus connected over USB:

```sh
cd firmware
cargo run --release
```

`cargo run` builds, flashes, and attaches a serial monitor in one step — the
crate's `.cargo/config.toml` wires a custom flash runner
(`scripts/flash-with-partition-table.sh`) that also lands the project's custom
flash-partition layout (needed for on-device message history). If `espflash`
can't auto-detect the serial port, pass it explicitly:

```sh
cargo run --release -- --port /dev/ttyACM0   # or COMx on Windows, /dev/cu.usbmodem* on macOS
```

At first boot an unprovisioned device shows a "connect me to an admin over
USB" screen and accepts no messages until provisioned (see below).

**Target-dir tree growth (known toolchain hazard).** The custom partition table
is handed to esp-idf-sys through `ESP_IDF_GLOB_PARTITIONS_*` in
`firmware/.cargo/config.toml`, whose glob is recursive over the whole
`firmware/` tree. It therefore also re-copies every `partitions.csv` it finds
under `firmware/target/**/out/`, recreating the `target/.../out/target/...`
path skeleton on each rebuild. The copies are CSV files and empty directories,
not real build artifacts, but repeated builds multiply them (observed: ~1.3 M
files / ~15 GB, enough to exhaust filesystem inodes). It is **not** a recursive
cargo build. `scripts/prune-nested-targets.sh` removes any `<...>/out/target`
trees, exits 0 when there is nothing to do, and is called by the Heltec V4
build scripts before every build; run it by hand if a plain `cargo build`/`cargo run`
leaves `firmware/target` growing. An absolute `CARGO_TARGET_DIR` avoids the
problem only if it points outside `firmware/`.

#### Heltec V4

The Heltec V4 is a separate board target behind the `board-heltec-v4` feature,
plus a quad-PSRAM `sdkconfig` overlay (the repo default is the T-Deck Plus's
octal configuration). The script applies both, and stamps which PSRAM mode the image
was compiled with into the boot log:

```sh
cd firmware
. "$HOME/export-esp.sh"
bash scripts/build-heltec-v4.sh          # build only
bash scripts/build-heltec-v4.sh --flash  # build, flash, then monitor
```

The Heltec V4's battery-meter details, GPS, antenna detection, and TX power
are recorded in
[Supported boards](#supported-boards).

#### Heltec touch calibration (the `diagnostics` build)

The CHSC6x calibration instrumentation only exists when `board-heltec-v4` and
`diagnostics` are enabled together: each touch event prints its raw point, the
raw→logical transform applied, and the running raw range, plus a long-press
summary — see `firmware_core::ui::chsc6x`'s `format_touch_event` /
`format_calibration_summary`. That combination has no build-script wrapper, so
the exact command is (the two environment variables are the same R2 quad-PSRAM
overlay and build-mode witness `build-heltec-v4.sh` sets, with `diagnostics`
appended to the feature list):

```sh
cd firmware
. "$HOME/export-esp.sh"
ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;sdkconfig.heltec-v4.defaults" \
MESHCADET_HELTEC_V4_PSRAM_MODE=quad \
cargo run --target xtensa-esp32s3-espidf --features board-heltec-v4,diagnostics
```

`cargo run` flashes through
`firmware/scripts/flash-with-partition-table.sh` and leaves the serial monitor
attached, which is where the calibration lines are printed. The same
permutation is compiled by `firmware/check-all-features.sh` (`[7/9]`), so it
cannot rot unnoticed between measurements.

**The same build answers "is my buzzer module fitted?"** On the first UI tick
after boot it plays one 150 ms burst at ~4 kHz (`play_diagnostic_burst` in
`firmware/src/ui/heltec_buzzer.rs`), so the owner hears a single short beep
from a working module without decoding a log line. Silence means either no
module in the bay or a module that is not being driven; as the caveat above
says, the firmware cannot distinguish those two. That self-test is
`diagnostics`-only by construction — it is never part of a production boot —
so the check leaves no tone in a shipped image.

### 3. Provisioning a device (the admin CLI)

The `host` crate provides `meshcadet`, a USB-serial CLI an admin uses to set
up a device — register contacts, channels, and room servers, set notification
defaults and a PIN, and later export history or reset a forgotten PIN. It's
part of the host-native workspace, so it builds and runs from the repo root:

```sh
cargo run -p host -- --port /dev/ttyACM0 status
cargo run -p host -- --port /dev/ttyACM0 identity
cargo run -p host -- --port /dev/ttyACM0 add-contact --pubkey <HEX64> --name "Alice" --telemetry
cargo run -p host -- --port /dev/ttyACM0 update-contact --pubkey <HEX64> --no-telemetry
cargo run -p host -- --port /dev/ttyACM0 update-contact --pubkey <HEX64> --name "Alice Renamed"
cargo run -q -p host -- gen-channel-secret --bits 256 \
  | cargo run -p host -- --port /dev/ttyACM0 add-channel --secret-stdin --name "family" --primary
cargo run -p host -- --port /dev/ttyACM0 update-channel --secret-env CHANNEL_SECRET --name "family-renamed"
cargo run -p host -- --port /dev/ttyACM0 add-room --pubkey <HEX64> --name "Lobby" --password-stdin
cargo run -p host -- --port /dev/ttyACM0 update-room --pubkey <HEX64> --name "Lobby Renamed"
cargo run -p host -- --port /dev/ttyACM0 commit
# Whole-config export/restore (`.mcbk`, unencrypted bearer secret — see warning below)
cargo run -p host -- --port /dev/ttyACM0 export-config --output backup.mcbk
cargo run -p host -- --port /dev/ttyACM0 import-config --input backup.mcbk
```

`export-config` writes contacts, channels, room guest passwords, effective
runtime settings, device name, region, admin PIN, and screen-lock PIN as a
versioned `.mcbk` backup (mode 0600, atomic temp+rename; refuses an existing
destination unless `--force`). **The backup is unencrypted and contains those
secrets — treat it like a password.** It never includes the Ed25519 identity
seed/private key (only the public key as informational metadata), message
history, learned room session state, replay state, advert timestamp, battery
calibration, GPS baud, or the radio preset. `import-config` validates the file
locally first, requires confirmation unless `--yes` (non-TTY fails without
`--yes`), replaces the whole configuration, and reboots the device to apply it
atomically via an NVS journal; identity and history are untouched. The web
provisioner exposes the same Backup & restore panel.

Existing contacts, channels, and rooms can be edited in place without removing
and re-adding them: `update-contact` changes telemetry and/or the display name
(telemetry changes apply to the live radio policy gate immediately on a
provisioned device), `update-channel` renames by full secret while preserving
the key/key length/default flag, and `update-room` renames by pubkey while
preserving the guest password and learned session state. The web provisioner's
Contacts/Channels/Room servers panels expose the same in-place controls. The
on-device contact/channel/room list labels refresh at the next reboot, while
`list-contacts`/`list-channels`/`list-rooms` and telemetry behavior update
immediately.

`gen-channel-secret` generates the channel secret itself — a CSPRNG (`OsRng`)
draw, `--bits 128` or `--bits 256` — rather than the admin hand-typing hex.
Pipe its output straight into `add-channel --secret-stdin` as shown above;
don't capture it into a shell variable and pass `--secret "$SECRET"` — a
command-substituted argument still lands on argv, visible to every other
user on the box via `ps`/`/proc/<pid>/cmdline` for as long as the process
runs, which defeats the point of keeping the secret off the command line.
`add-channel --secret <HEX64>` still accepts a hand-supplied 32- or 64-char
hex string too (e.g. one shared out-of-band by another admin) via the same
`--secret-file`/`--secret-env`/`--secret-stdin` sources; `add-channel` warns
on stderr if the supplied secret looks like an obviously weak placeholder
(all-zero, a repeated byte, a simple sequential run).

Flashing and provisioning can also be done straight from a browser, no
toolchain install required — see [`site/README.md`](site/README.md) for the
web flasher and the web provisioner (whose **Room servers** panel mirrors
the CLI's `add-room`/`list-rooms`/`del-room`).

Run `cargo run -p host -- --help` for the full command list. Physical USB
possession of the device is the sole authentication factor for provisioning
(see [ADR-0001 §4](docs/adr/0001-charter.md)).

## Dependencies

Notable direct dependencies (see `Cargo.lock` for the full resolved graph):

- [Slint](https://slint.dev/) — the touch-screen UI toolkit (software
  renderer, no GPU). See [ADR-0003](docs/adr/0003-ui-toolkit.md) for why.
- `esp-idf-svc` / `esp-idf-hal` — ESP-IDF (std) bindings used by the firmware.
- `mipidsi` / `embedded-graphics` — the ST7789 display driver stack.
- `clap` — the host CLI's argument parsing.

A full third-party dependency license audit is at
[`docs/licensing/DEPENDENCY-AUDIT.md`](docs/licensing/DEPENDENCY-AUDIT.md),
with the complete resolved license list in
[`docs/licensing/THIRD-PARTY-LICENSES.md`](docs/licensing/THIRD-PARTY-LICENSES.md).

## License

GPLv3 — see [`LICENSE`](LICENSE). Chosen because `firmware/` reaches into
`i-slint-core` internals (`RendererSealed` et al.), and GPL-3.0-only is the
license Slint offers for that with no separate royalty/registration agreement.
Upstream attribution (MeshCore, RadioLib, Meshtastic): [`NOTICE`](NOTICE).

MeshCore, MeshCadet, T-Deck, LILYGO, Heltec, ESP32, Espressif, LoRa, and
Semtech are trademarks of their respective owners; use here is nominative
and implies no affiliation or endorsement.

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md) for how to build, test, and submit
changes.

## Security

See [`SECURITY.md`](SECURITY.md) for the threat model, known limitations, and
how to report a vulnerability.
