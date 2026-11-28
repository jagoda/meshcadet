# ADR-0016 — Board Abstraction and Second-Board Support: Compile-Time Board Tables, Orthogonal Variants, and a T-Deck Parity Gate

- **Status:** Proposed (2026-11-26)
- **Deciders:** Maintainer design review
- **Supersedes:** —
- **Implements:** ADR-0005 (`firmware-core` as the host-testable home for pure
  logic and pure data)
- **Depends on:** the T-Deck UI regression gate (D4) — a hard prerequisite for
  D3's slice (c), not a deliverable of this ADR
- **Consumes (do not re-derive):** the board-difference and code-coupling
  survey from the prior board-support investigation. Its counts (≈1.8k
  genuinely board-bound lines, ≈2.9k already pin-injectable lines) are inputs
  to this record, not claims re-derived here.
- **Code:** none. This ADR is docs-only — no firmware, `firmware-core`,
  config, or build-file change accompanies it. Every slice in D3 lands as its
  own change.

## Context

**There is no board abstraction in this repository.** Not a Cargo feature, not
a trait, not a `board/` module: `firmware/src/` has no such module, and
`firmware/Cargo.toml`'s feature list contains exactly `default`, `hil` and
`diagnostics`. Board identity is implicit, and it is spread across the places
a *build* reads rather than the places a reader looks:

| Board fact | Where it is encoded today |
|---|---|
| SoC / target triple | `firmware/.cargo/config.toml` (`[build] target = "xtensa-esp32s3-espidf"`, `[env] MCU = "esp32s3"`) |
| flash size | `firmware/sdkconfig.defaults` (`CONFIG_ESPTOOLPY_FLASHSIZE_16MB=y`) |
| flash layout and offsets | `firmware/partitions.csv` |
| PSRAM size and mode | `firmware/sdkconfig.defaults` (`CONFIG_SPIRAM_MODE_OCT=y`) |
| panel geometry | `firmware/src/ui/display.rs` (`DISPLAY_WIDTH = 320`, `DISPLAY_HEIGHT = 240`) and `firmware/src/ui/platform.rs` (native 240×320 portrait → 320×240 landscape) |
| radio pins | `firmware/src/radio.rs` (`PIN_POWERON`, `PIN_SCK`, `PIN_MISO`, `PIN_MOSI`, `PIN_CS`, `PIN_RST`, `PIN_BUSY`, `PIN_DIO1`) |
| display pins | `firmware/src/main.rs` (CS 12, DC 11, RST 16, backlight 42; shared bus 40/41/38) |
| touch and keyboard I²C | `firmware/src/main.rs` (SDA 18 / SCL 8) and `firmware/src/ui/touch.rs`'s hardware header |
| keyboard / trackball pins | `firmware/src/main.rs` (trackball 3/15/1/2/0), `firmware/src/ui/keyboard.rs`, `firmware/src/ui/trackball.rs` |
| battery ADC pin and divider | `firmware/src/main.rs` (GPIO4) and `firmware/src/battery.rs` (`DIVIDER_RATIO`) |
| GPS UART pins | `firmware/src/main.rs` (GPIO43/44) and `firmware/src/gps.rs` |

The repo-root `sdkconfig.defaults` is a third copy of some of the same facts —
a reference copy that is explicitly *not* consumed by the build, which has to
restate the T-Deck's 8 MB octal PSRAM choice in prose so a reader does not
mistake it for a second source of truth. That is the shape of the problem:
board facts are copied rather than modelled, and a copy can be correct today
and drift silently tomorrow.

The concrete driver types make the coupling explicit at the UI seam.
`UiRuntime` holds `TDeckDisplay<'d>`, `TouchDriver<'d>`,
`Option<KeyboardDriver<'d>>` and `Option<trackball::TrackballDriver<'d>>` as
fields (`firmware/src/ui/mod.rs:746-756`), and `ui_task::UiHardware`
(`firmware/src/ui_task.rs:177`) is the single by-value struct that carries
their construction inputs across the task boundary. There is no place to
substitute a different panel or a different touch controller without editing
those types and their construction call site. A prior pass counted roughly
1.8k lines of genuinely T-Deck-bound code.

**What is already portable, and why that matters.** Roughly 2.9k lines are
already free of board-specific pin decisions: `radio.rs` (1,043 lines),
`battery.rs` (423) and `gps.rs` (1,298) take their pins by argument or expose
them as constants a caller can bind, `pm.rs` (176) is SoC-level and has no
board pins at all, and `firmware-core` (ADR-0005) already holds the pure logic
those modules delegate to. Two further precedents constrain the
design. `hil` is an existing build-role selector that compiles the firmware
without real hardware — it pins a compiled identity and drops the UI entirely
— while leaving the pin map untouched; it is a *role* selector, not a hardware
model. And `firmware`'s own `#[cfg(test)]` blocks type-check but never execute
(`firmware/Cargo.toml:36` sets `harness = false`, and the detached workspace is
never built at the repo root), so host-testable logic has to live outside
`firmware/`, in `firmware-core`.

**The second board.** The Heltec WiFi LoRa 32 V4 with the touch expansion kit
is the same SoC family (ESP32-S3), the same 16 MB flash with the same flash
offsets and the same bootloader/partition-table placement, and an ST7789
240×320 panel — the exact native geometry `firmware/src/ui/display.rs` already
declares and rotates to the 320×240 logical surface the Slint UI is built for.
Bootloader, partition table and UI layout are therefore all unchanged. That is
why this is feasible at all: the work is board *data*, not a second firmware.

What differs, from the prior investigation:

| Axis | T-Deck Plus | Heltec V4 + touch kit |
|---|---|---|
| PSRAM | 8 MB octal (`CONFIG_SPIRAM_MODE_OCT=y`) | R2: 2 MB quad; R8: 8 MB octal (GPIO33–37 reserved) |
| touch controller | GT911 | CHSC6x |
| display SPI | 4-wire (MISO present on the shared bus) | R2 TFT kit: 3-wire, no MISO; R8 TFT kit: MISO on GPIO45 |
| front end | none | external FEM with a PA path |
| rail control | `BOARD_POWERON` on GPIO10 | Vext rail enable |
| keyboard | ESP32-C3 co-processor over I²C | none — UI-drawn on-screen keyboard (D6) |
| trackball | five GPIOs | none — touch only (D6, Open question 4) |
| battery ADC | GPIO4 plus a board divider | different pin and divider |
| GNSS | GPIO43/44 UART | different pins |

**The hard constraint is that the T-Deck must never regress.** It is the only
shipped target, and this ADR's slice ordering exists to make that constraint
*checkable* rather than aspirational.

**Safety is a first-class requirement, not a correctness side-note.** Four
misconfigurations in this space risk physical damage rather than a visible
malfunction:

1. Driving the SX1262 at 22 dBm while an external FEM PA path is enabled
   overdrives the front end.
2. Flashing the wrong board's image drives peripheral pins at 40 MHz —
   including pins that are power rails or front-end controls on the other
   board.
3. Selecting the wrong PSRAM mode drives octal data pins (GPIO33–37) that are
   peripherals on the board that does not have octal PSRAM.
4. GPIO45 is a boot strap (`VDD_SPI` voltage) on this SoC, the T-Deck's
   `PIN_DIO1`, and on the Heltec TFT kit either the touch INT line (R2) or LCD
   MISO (R8). A pin number is not a role, and a boot phase is not a runtime
   phase.

An abstraction that makes these facts representable as data is worth having
even if only one board ever ships. An abstraction that hides them behind a
runtime enum would be worse than today's literals, because the damaging
decisions are made before or during boot — before any runtime probe could be
trusted.

**Scope.** This ADR records a decision for review. It is `Proposed`. No
existing firmware code moves until it is accepted, and each slice below lands
as its own change with its own review and its own proof.

## Decision

### D1 — Board facts are compile-time data in `firmware-core`

Board facts live as **data**, not as `#[cfg]` branches scattered through
drivers and not behind a runtime object. The home is the
`firmware_core::board` module — `firmware-core` depends only on `protocol`, is
host-tested by `cargo test --workspace`, and is already the project's answer to
"firmware tests never run" (ADR-0005). The board data model must therefore
contain **no `esp-idf` types at all**: GPIOs are `u8` numbers and enums, never
`esp_idf_hal::gpio::GpioN`.

```rust
pub struct Claim {
    pub gpio: u8,
    pub role: Role,
    pub kind: Kind,
}

pub enum Kind {
    /// ESP32 input only.
    Input,
    /// ESP32 output only.
    Output,
    /// Bus line that can change direction (I²C, USB data).
    Bidirectional,
    /// ADC input.
    Analog,
    /// Board-owned. Firmware must not touch it; generic code must not claim it.
    Reserved,
    /// Input that is also an ESP32-S3 boot strap. It can be read, but driving
    /// or repurposing it during boot is hazardous.
    StrapInput,
}
```

`Role` is a closed enum of the roles this firmware actually binds (radio
CS/RST/BUSY/DIO1, display CS/DC/RST/backlight, I²C SDA/SCL, rail enable, touch
INT, battery ADC, GNSS TX/RX, the optional keyboard/trackball/FEM roles, and a
`BoardReserved(u8)` placeholder for a pin with no firmware-visible role).
`Role::is_output()` records which roles are unambiguously driven, so
validation can reject an output role mislabelled `Reserved`/`StrapInput`.
Closed rather than `&'static str` so a missing or misspelled claim is a
compile/test failure, not a runtime absence. The non-pin facts are a separate
struct, because they describe the build's flash/PSRAM/FEM configuration rather
than a driver's wiring:

```rust
pub struct BoardProfile {
    pub board: BoardId,
    pub memory: Option<MemoryVariant>,   // None for the T-Deck
    pub flash_mb: u8,
    pub psram: Option<PsramProfile>,     // size_mb + mode (Quad/Octal)
    pub fem_pa_path_capable: bool,
    pub text_entry: TextEntry,           // D6 — physical keyboard or on-screen
}
```

Three properties are the point:

1. **`Reserved` is not "unused".** It means *board- or SoC-owned and must not
   be touched*: power rails, front-end controls, flash/PSRAM data lines. The
   table declares them so that a conflict is representable and therefore
   testable — the octal-PSRAM hazard (GPIO33–37) is a validation failure on
   the host, not a boot-time surprise on a bench.
2. **`StrapInput` is not `Input`.** It is an input whose level is sampled by
   the boot ROM, so the table must record it, the accessor must be input-only,
   and the claim must carry the documented reset-state constraint. GPIO45 is
   the worked example: a strap used as the T-Deck's radio DIO1, and on the R2
   TFT kit as the touch INT line.
3. **The pin map is one table per `BoardVariant`**, with a pure `validate`
   that checks the whole set. At minimum: no duplicate GPIO claims; a
   `Reserved` pin carries `Role::BoardReserved(gpio)` rather than a
   firmware-visible role; memory-mode reservations do not collide with board
   claims; every capability the profile declares has the claims it needs (a
   FEM PA path implies PA-enable *and* bypass control, and D6's
   `TextEntry::PhysicalKeyboard` implies the keyboard's claim, while
   `TextEntry::OnScreen` implies none and requires a touch controller); the
   panel variant is compatible with the board id; every role the firmware
   requires is present.
   A duplicate that is a declared hardware fact — the T-Deck genuinely routes
   GPIO16 to both LCD reset and touch INT — is listed in the table's
   `known_conflicts`, still reported by the raw check, and classified as
   documented rather than silently dropped.

Radio power is a checked function, not a driver literal:

```rust
pub const fn checked_radio_dbm(
    requested: u8,
    kind: FemKind,
    mode: FemMode,
) -> Result<u8, RadioClampError>;
```

It returns `Err` when the request exceeds what the detected front end and the
selected mode permit — `TxDisabled` for a disabled or not-yet-identified FEM,
`AboveRadioMax` above the SX1262's own 22 dBm ceiling, and `ExceedsClamp`
above the mode's safe input. `BoardProfile::checked_radio_dbm` is a thin
method that delegates to it. It does **not** silently clamp: a silent clamp is
how a 22 dBm request becomes a lower-power transmission with no log, no test
failure, and an invisible coverage hole in the field. The caller must choose a
lower value deliberately, and the error names the constraint that refused it.

Board selection stays a build-time act — a Cargo feature (or equivalent build
selector) chooses which `BoardVariant` is compiled — but the selector chooses a
*table*, and no driver contains a board conditional. The distinction matters:
features are the selector, the table is the model. "Feature flags only, with
no data model" is rejected in Alternatives.

**D1 lands with no consumer.** Slice (a) adds the tables and their tests;
nothing in `firmware/` reads them. A defect in the table therefore cannot
become a boot regression, and the data can be reviewed as data.

**Implementation note (2026-11-26).** The slice (a) validator on branch
`board-table` checks duplicate GPIOs (across all three `FemKind` states) and
rejects an output role claimed as `Reserved`/`StrapInput`; board/panel
compatibility is enforced structurally by `BoardVariant`; the
capability-completeness checks above remain an obligation of the leg that
wires the tables to drivers.

### D2 — Four orthogonal axes, one variant enum

A single `BoardId` enum with a value per product would be wrong, because four
independent things vary:

| Axis | Values in scope | Why it is its own axis |
|---|---|---|
| board | `BoardId::{TDeckPlus, HeltecV4}` | PCB design: pin routing, connectors, fitted peripherals |
| memory variant | `MemoryVariant::{R2, R8}` (2 MB quad / 8 MB octal) | BOM flavour; selects the PSRAM mode, which is the damaging variable |
| panel variant | `PanelVariant::{Bare, TftKit}` (SSD1306 OLED / ST7789 + CHSC6x) | the UI's geometry contract; only the TFT kit is the 320×240 ST7789 |
| FEM kind | `FemKind::{Gc1109, Kct8103L, Unknown}` | a fitted front end is a runtime fact, not a build target |

The compile-time tuple is `BoardVariant` — `BoardVariant::TDeckPlus`, or
`BoardVariant::HeltecV4 { memory, panel }` — and `BoardVariant::profile()`
returns the non-pin `BoardProfile`. The landed API makes the product matrix a
**closed enum** rather than a fallible constructor: only the variants
enumerated in `ALL_BOARD_VARIANTS` can be named, and adding an unreal
combination is a source change, not a runtime value. `FemKind` is detected at
runtime and is deliberately not part of `BoardVariant`; `FemMode` carries the
requested TX path and is resolved against the detected part.

**A fifth per-board fact is deliberately not an axis: text entry (D6).**
`TextEntry::{PhysicalKeyboard, OnScreen}` is a `BoardProfile` field, not a
`BoardVariant` value, because it does not vary independently of the board: the
T-Deck's keyboard is wired to its I²C bus and the Heltec has no keyboard in any
configuration. As an axis it would enumerate combinations that cannot exist —
a T-Deck with an on-screen keyboard, a Heltec with a C3 co-processor — which is
the same matrix-honesty argument that keeps memory flavour and panel variant
separate. It belongs with the other per-board facts a reader scans (`board`,
`memory`, `flash_mb`, `psram`, `fem_pa_path_capable`) so the profile stays the
single answer to "what does this board have".

**Why memory flavour must not be folded into board revision.** Four reasons,
in increasing order of severity:

1. *Categorical.* A board id names a PCB design. A memory flavour names one
   BOM option fitted to that PCB. Encoding the second inside the first forces
   either a duplicate board id per flavour (and every board fact duplicated
   with it) or a "revision" that is not a revision.
2. *Matrix honesty.* The real product matrix is not the Cartesian product of
   everything. The T-Deck is fixed at 8 MB octal; the Heltec family has both
   `R2` (2 MB quad) and `R8` (8 MB octal), and which of those ship with which
   panel kit is an inventory fact. Separate axes let the variant set be
   enumerated explicitly (`ALL_BOARD_VARIANTS`) instead of collapsing into
   plausible-looking board names.
3. *The failure mode follows the mode, not the PCB.* Octal PSRAM drives
   GPIO33–37. If the mode is keyed off a board string, an `R2` board flashed
   with an `R8`-keyed image gets octal mode and drives those pins — the exact
   damage case this ADR exists to prevent. The landed `R8` tables show this
   is not a one-bit variation: Vext moves to GPIO40, GNSS enable to GPIO42,
   GPIO33–37 become `Reserved`, and the ADC-divider enable disappears. Keying
   the mode off the memory axis makes the selector and the hazard the same
   variable.
4. *The flasher asks two questions.* A user picks a board and a memory
   flavour. If those are one string, the flasher has to parse board names;
   if they are two fields, it can validate the pair against the same matrix
   the firmware is built from.

The same reasoning applies to the panel. `PanelVariant::Bare` is an SSD1306
OLED, not the 320×240 ST7789 the Slint layout is built for, so the "no re-layout" argument is
scoped to the TFT kit and does not extend to the bare board. Panel variant is
therefore an axis, not a profile bit. It also carries more than geometry:
`firmware/src/ui/display.rs`'s own comments record hard-won panel-init facts
(RGB vs BGR colour order, inversion, rotation) and `ui/platform.rs` carries the
native-portrait → logical-landscape touch transform. Those are per-panel facts,
and the implementing leg must pin them with host tests rather than inherit the
T-Deck's values by default.

**The FEM is runtime-detected, not a build target.** A compile-time FEM target
would have to be correct about which module is fitted; a wrong guess produces
the overdrive hazard directly. A runtime fact can at least be wrong
*observably*. This ADR fixes that the state is `FemKind` — `Gc1109`,
`Kct8103L`, or `Unknown` — that `FemMode` carries the requested TX path, and
that `Unknown` fails closed for high power. The module documents
identification through GPIO2/FEM probing (GPIO2 is the `FemCsd` control line
in the tables); the probe protocol itself is not specified here.

### D3 — Additive slices, T-Deck first

The seam is introduced additively, in four slices. Each is independently
reviewable, independently revertable, and has an explicit exit criterion.

| Slice | What lands | Consumed by | Proof required before the next slice |
|---|---|---|---|
| **(a)** | board tables + validation in `firmware-core` | nothing | host tests green; T-Deck build unchanged |
| **(b)** | on-device pin-map dump (`--features diagnostics`) | boot log only | dump emitted on the T-Deck and matches the table; no boot-path change |
| **(c)** | T-Deck pin constants move into the board module; existing call sites read them | the existing T-Deck path | dump byte-identical to (b)'s, **and** UI regression gate green |
| **(d)** | second board: table + profile + driver selection | a new build target | (a)–(c) proofs still green on the T-Deck; second board verified on hardware |

**(a) — data, consumed by nothing.** The tables, `BoardVariant`,
`BoardProfile`, `validate` and `checked_radio_dbm` land with their host tests.
Nothing in `firmware/` imports them. This is the slice that makes the model
reviewable without risking a boot path.

**(b) — the pin-map dump.** Under `--features diagnostics`, boot prints one
deterministic block, every line prefixed `board: `:

```text
board: begin format=1
board: board_id=TDeckPlus board_variant="T-Deck Plus" memory=none panel=none
board: fem_kind=none fem_mode=none
board: profile flash_mb=16 psram_size_mb=8 psram_mode=Octal fem_pa_path=false
...
board: pin=45 role=RadioDio1 kind=StrapInput
...
board: pinmap=0123456789abcdef
board: end pins=27
```

Pin lines are sorted by `(gpio, role, kind)`; `pinmap` is an FNV-1a 64
checksum over exactly that ordered sequence. The dump **must be derived from
the same table the firmware consumes** — a hand-written log line proves
nothing. The checksum is the diffable artefact: the `pinmap=` line from the
build before slice (c) and the build after it must be identical for the
T-Deck. That is the wiring half of the parity proof, and no host test can
substitute for it.

**(c) — move, do not retype.** The T-Deck's literals move into the board
module and the existing call sites read them. This is a **pure move**: the
same GPIO numbers, bound to the same roles, constructed in the same order, with
the same ownership. A value change in this slice is a review failure, not a
judgement call. Mechanically checkable: each moved number appears exactly once
in the board table and nowhere else as a bare literal in `firmware/src/`. No
driver construction changes here — that is (d)'s job.

**(d) — only now the second board.** Add its table and profile, then the
driver-selection points its differences actually require (touch controller,
display interface construction, rail control, battery ADC, GNSS, and the FEM
power path). No T-Deck path becomes generic before a second board needs it;
where one does, the T-Deck instantiation must reproduce (b)'s dump and (c)'s
gate result. The second board's own support is not part of this ADR's
acceptance — it is the slice that this ADR makes safe to attempt.

**The default target is the T-Deck**, stated in one place and asserted by a
test. Changing the default is a reviewed decision, never a side effect of
adding a table.

**Implementation status (2026-11-26).** Slice (a) is on branch `board-table`
(commit `feec672`); slice (b) is on branch `pin-dump` (commit `a3243d4`),
based on `board-table`. Neither is an ancestor of `main` in the worktree this
ADR was revised against. Slices (c) and (d) are outside this revision; the API
names in this ADR follow the two branches above.

**One unavoidable piece of code.** `esp-idf-hal`'s pin singletons are distinct
types (`Gpio4`, `Gpio45`, …), so a numeric claim cannot be indexed at runtime;
somewhere there must be a `match` from a claimed `u8` to the concrete
`GpioN`. That match is board-independent, mechanical, and must fail to compile
if a claim has no arm. It is the single place where table data becomes real
hardware, and it should be generated or exhaustively checked rather than
maintained by eye.

### D4 — The T-Deck regression gate is a prerequisite for slice (c)

Slice (c) claims to be behaviour-preserving. The claim needs an oracle. The
repo's `firmware` tests cannot be it (`harness = false`; they never execute),
and no HIL rig exists for the new board. The oracle is the T-Deck UI regression
gate: a golden-framebuffer hash test over the host simulator rigs, paired with
an `xtask` check that keeps those rigs synchronised with the real firmware
screens.

**Mechanism — the golden-framebuffer gate.** `ui_sim/tests/golden_framebuffers.rs`
renders all twelve gated `ui_sim` rigs, each in its own process (Slint permits
one `Platform` per process), and compares each framebuffer against
`ui_sim/tests/golden/framebuffers.golden`. The hash is FNV-1a 64 over the
framebuffer's exact bytes — width, height, then every RGB565 pixel as a
little-endian `u16` — so the PNG encoder is not in the path and cannot move the
gate. An 8×6 grid of 40×40-pixel block hashes is committed alongside it so a
failure reports rough magnitude and location — for example `1 of 48 (40x40 px)
blocks differ, first differing block at x=280, y=200` — instead of only
"hashes differ". Determinism is enforced by registering the real on-device
`MeshCadetEmoji` bitmap font on every gated rig and pinning a fixed sentinel
version for the splash capture; `build.rs`'s font-provisioning lint fails the
build if a gated rig drops that registration.
`UPDATE_GOLDEN=1` is the only write path; a normal `cargo test` never writes.
It runs as an ordinary integration test, so `cargo test --workspace` picks it
up with no workflow change.

**Mechanism — the markup drift guard.** A golden hash proves the *rig's*
pixels did not change. It cannot prove the rig is still a copy of the real
screen, which is the classic way a golden gate rots into certifying a stale
mirror. `xtask verify-screen-markup-drift`
(`xtask/src/screen_markup_drift.rs`, also a `#[test]`) closes that half: it
extracts each `slint!{}` block from `firmware/src/ui/screens/*.rs`,
normalises comments and whitespace (including one documented import-path
rewrite), and compares the result literally against the corresponding rig's
hand-copied block. Firmware is the source of truth. The only differences
permitted are an explicit, finite list of documented per-rig substitutions,
and a substitution that stops matching fails the check — an exemption cannot
silently widen.

**Known coverage gaps, stated rather than papered over:**

| Gap | Consequence |
|---|---|
| `admin_menu.rs`, `gps_status.rs`, `pin_entry.rs` and `unprovisioned.rs` have no full-markup rig (`gps_status_rows` is a `StatusRow`-only proof; `HostSimUi` is deliberately not a mirror) | their markup is not compared by the drift guard |
| documented per-rig substitutions (import paths, backdrop-image binding, `lock_screen`'s omitted backdrop/fade layers, `splash_lineart`'s pinned version, `compose_promo`'s unported colour-emoji cell) | those regions are exempted, not compared |
| the comparison is static markup only | runtime-formatted content (contact names, message bodies, GPS telemetry strings) is not traced |
| the gate renders the host rigs, not the firmware binary | it proves the rigs' pixels; the real screen is only as faithful as the drift guard's copy |
| it says nothing about wiring, pin assignment, SPI configuration or panel init | a swapped GPIO produces identical pixels |

**Why an image-level gate is worth its maintenance cost for a
behaviour-preserving refactor.** Five reasons:

1. It is the only *executable* evidence for the half of the system this
   refactor touches. `firmware`'s tests type-check and never run; the UI is
   exactly where the refactor threads new data through `UiRuntime`'s
   construction.
2. The refactor's risk is not "the UI was redesigned" — it is "a default moved
   while the UI was being genericised". A panel-variant default, an init
   sequence, a colour-order or rotation constant, a driver being substituted:
   all of those change pixels, and all of them are invisible to type checking.
3. It sits on the seam. `UiRuntime` holds the concrete driver types; slice (c)
   edits their construction inputs and slice (d) introduces selection. A gate
   over the rendered result is the closest observable to "the T-Deck still
   boots the same UI".
4. It is cheap because the gate is already written. The marginal cost is one
   expectation update per intentional pixel change — which is precisely the
   moment a reviewer should look — plus keeping the drift guard's finite
   exemption list honest, which fails loudly when it goes stale.
5. It makes "behaviour-preserving" falsifiable. Without it, the claim is
   reviewable only by reading a diff of pin constants, which is exactly the
   kind of diff where a transposed digit looks plausible.

The honest limit: it is **necessary, not sufficient**. It cannot prove wiring,
and it cannot prove the panel lights up. Slice (b)'s dump diff is the wiring
half; on-device boot remains a device predicate (Consequences).

*State at the time of writing:* the gate lands as its own change on branch
`regression-gate` (commit `a4506a9`), which is not an ancestor of `main` in
the tree this ADR was revised against. D3's ordering is what makes that a
prerequisite rather than a footnote: slice (c) must not begin until the gate
is on `main` and green.

### D5 — Failure modes are made unrepresentable where possible

The rule is: if a misconfiguration can be expressed as an ordinary value, it
will eventually be expressed by accident. Prefer a type that cannot be
constructed wrongly over a runtime check that has to remember to run.

- **Claims produce handles; `Reserved` produces none.** A driver obtains a pin
  handle only through a claim of the role it needs. A `Reserved` pin carries
  `Role::BoardReserved(gpio)` and no role a driver can ask for, so "do not
  touch GPIO33–37" is not a comment a future change can ignore — there is no
  role to request. A missing or duplicate claim is a validation failure, and
  on the firmware side a missing `match` arm is a compile error.
- **`StrapInput` produces an input-only handle.** Its reset-state constraint
  travels with the claim. Output configuration of a strap pin is not
  representable, so the GPIO45-as-touch-INT case cannot become
  GPIO45-as-an-output by a one-line edit.

  The handle layer these two bullets describe is not built yet — the
  `firmware-core` module is data-only. Until it exists, `validate` plus the
  table are the enforcement point; the decision stands for the leg that wires
  drivers.
- **`checked_radio_dbm` returns `Result`.** Overdrive is an error path,
  not a clamp. There is no "just cap it" branch to hide behind.
- **High power is an opt-in `FemMode` variant with witnesses.**

  ```rust
  pub enum FemMode {
      Disabled,
      Bypass,
      Pa22,
      PaBoost28(Boost28Authorization),
  }

  impl FemMode {
      /// Both witnesses are required; neither has a `Default`.
      pub const fn pa_boost_28(
          supply: BoostSupply,   // BoostSupply::OneAmpPlus
          antenna: AntennaState, // AntennaState::Attached
      ) -> Self { /* PaBoost28(Boost28Authorization { .. }) */ }
  }
  ```

  `Boost28Authorization` has a private field, so `FemMode::PaBoost28` cannot
  be constructed outside the module without going through `pa_boost_28`. The
  only construction path is
  `FemMode::pa_boost_28(BoostSupply::OneAmpPlus, AntennaState::Attached)`.

  A boolean `fem_pa_enabled: true` can be flipped by a config typo and reads as
  ordinary data at the call site. A witness type cannot appear without a
  deliberate construction site, it shows up in the diff, and it cannot be
  defaulted. **Honest caveat:** a witness is a type-level record of a *human
  assertion*, not a sensor reading. The firmware cannot sense the supply's
  current capability or whether an antenna is attached. What the type buys is
  that the assertion is explicit, single-sited and reviewable — not that it is
  true.
- **`FemKind::Unknown` fails closed.** An undetected front end resolves to
  `FemMode::Disabled`, so TX is refused entirely, never treated as "no FEM".
- **The PSRAM mode is not type-enforceable**, because it is an `sdkconfig`
  decision consumed before Rust runs. `BoardProfile.psram` declares the
  intended size/mode and the tables reserve GPIO33–37 on `R8`, but nothing
  yet compares the declaration against the build's `sdkconfig`. The
  compensating mechanism is a host-runnable consistency check between the
  selected variant's declared PSRAM mode and the build's `sdkconfig`, plus the
  GPIO-conflict validation in D1; the implementing leg must add that check in
  the same slice that adds the memory axis.
- **What cannot be made unrepresentable: the wrong image on the right board.**
  No Rust type prevents a user from flashing a T-Deck build onto a Heltec. The
  mitigation has to be loud and early: a boot-time identity check against an
  on-device board witness, *before any pin is configured*, failing closed
  (refuse to drive) rather than assuming. The mechanism for that witness is
  not established by this ADR and is a prerequisite the implementing leg must
  satisfy before slice (d) ships; if no reliable signal exists, that fact must
  be recorded and compensated for in the flasher rather than silently skipped.

### D6 — Text entry follows the hardware, selected at compile time

**Decision.** A board with a physical keyboard uses only that keyboard. A
board with no physical keyboard gets an on-screen keyboard. Neither device
offers the other's input method, and neither build contains the other's
text-entry code.

| Board variant | Physical keyboard | On-screen keyboard |
|---|---|---|
| `BoardVariant::TDeckPlus` | fitted: ESP32-C3 co-processor over I²C, with its own backlight and modifier handling | **not provided, not linked** |
| `BoardVariant::HeltecV4` + `PanelVariant::TftKit` | none | **provided**: drawn by the UI |
| `BoardVariant::HeltecV4` + `PanelVariant::Bare` | none | neither — the bare OLED has no Slint UI at all (D2) |

**The two input methods answer different constraints, not a preference.**

- The T-Deck already has a keyboard on the I²C bus with its own backlight and
  modifier handling. Adding a touch keyboard on a 320×240 surface would
  consume roughly half the screen for something the device already does
  better.
- The Heltec has no keyboard and no room for one; the touch kit is the only
  input hardware it has. Without an on-screen keyboard it has no text entry at
  all, and compose is unreachable.

**Compile-time inclusion, not runtime suppression.** The on-screen keyboard is
linked only into a build whose board declares `OnScreen`. Three things follow
from that one choice:

1. *The T-Deck binary contains no on-screen-keyboard code at all.* "The
   T-Deck UI is unchanged" becomes a property of the binary rather than a
   property of a runtime branch, and the existing golden-framebuffer gate (D4)
   stays meaningful without modification — there is no code path by which a
   mis-set flag reaches a T-Deck frame.
2. *There is no state space to test across boards.* A runtime toggle would have
   to be exercised on both boards, and would create combinations that are not
   products (a T-Deck showing an on-screen keyboard, a Heltec drawing a
   keyboard it does not need).
3. *A board capability cannot be misconfigured at runtime.* It is a value in
   the table, checked on the host with the rest of the table (D1), and the
   wrong side of it cannot be selected by a setting, a probe result or a
   flashed config.

**What the decision obliges.** Four things, in the order they become
load-bearing:

1. **`TextEntry` is a first-class capability on `BoardProfile`.** The board
   model already separates what a board *is* (the `BoardVariant` key) from what
   it *has* (the `BoardProfile` facts); text entry is the second kind, named in
   the module's existing vocabulary for a closed set of board facts:

   ```rust
   /// How a board accepts text. A property of the fitted input hardware, so
   /// it is never a runtime preference and never both at once.
   pub enum TextEntry {
       /// A physical keyboard is fitted. No on-screen keyboard is provided
       /// or linked into this build.
       PhysicalKeyboard,
       /// No physical keyboard; the UI supplies an on-screen keyboard.
       OnScreen,
   }

   pub struct BoardProfile {
       // ...
       pub text_entry: TextEntry,
   }
   ```

   Both boards declare one: `T_DECK_PLUS_PROFILE` is
   `TextEntry::PhysicalKeyboard`; `HELTEC_V4_R2_PROFILE` and
   `HELTEC_V4_R8_PROFILE` are `TextEntry::OnScreen`. The module's conventions
   apply to the new enum as they do to `MemoryVariant`, `PanelVariant` and
   `FemKind`: an `ALL_TEXT_ENTRIES` const for exhaustive host tests, a stable
   `key()` and a `Display` string for the diagnostics dump, and a closed
   variant set. D1's capability-completeness check extends to it, so a table
   and its declared input method cannot disagree on the host.

   *Two implementation notes.* First, `BoardVariant::profile()` currently
   delegates to `MemoryVariant::profile()`, so `BoardProfile` carries no panel
   field: `TextEntry::OnScreen` is a property of the Heltec board (it has no
   keyboard in any configuration) while the panel axis still decides whether
   there is a UI to draw it into — the `Bare` panel has no Slint UI, so it has
   no text-entry path to configure either way. Second, the diagnostics dump's
   profile line gains `text_entry=…`. The `pinmap=` checksum that D3's parity
   proof relies on is unaffected, because it hashes only the
   `(gpio, role key, kind key)` triples; but the profile line's *text* changes,
   so the field must land before the (b)/(c) dump comparison is recorded, or
   that comparison must be scoped to the `pinmap=` line.

2. **The compose screen's assumption becomes a per-board fact.**
   `firmware/src/ui/screens/compose.rs:402` states, as a global fact,
   "Physical keyboard is the only text-entry path (no on-screen keyboard)".
   After D6 that is true only in a build whose profile declares
   `PhysicalKeyboard`; the screen needs a text-entry surface that is present or
   absent by capability, and the comment must be scoped to the capability
   rather than left as a claim about the product. The selector is the one D1
   already chose — a Cargo feature chooses the board and therefore its table —
   so the gate is written against the capability and no driver grows a board
   conditional (A4). Note that `firmware/src/ui_task.rs:345`'s "running
   touch-only (no physical keyboard)" is a different thing: it is the T-Deck's
   degraded path after a keyboard probe failure, not a board whose declared
   text entry is `OnScreen`. D6 does not make that fallback a supported
   configuration, and the two must not be conflated in code or in the UI.

3. **The regression gate needs a board axis — and that is not free.** The
   `ui_sim` rigs and the golden baselines encode T-Deck screens only:
   `ui_sim/src/golden.rs`'s `RIGS` is a flat list of twelve rig names, and
   `ui_sim/tests/golden/framebuffers.golden` holds twelve `size = 320x240`
   expectations with no board key. Size cannot distinguish the boards, because
   the Heltec TFT kit also renders at 320×240 logical after rotation, so the
   key has to be the board. Testing the Heltec's on-screen keyboard without
   hardware therefore means rendering that board's variant on the host:

   - the simulator gains a board selection (rig → board + screen), and the
     on-screen-keyboard screens need their own rigs;
   - the golden baselines gain a per-board set, and `UPDATE_GOLDEN=1` becomes a
     per-board write;
   - the markup drift guard's finite per-rig substitution list grows, because
     a Heltec compose variant's markup is not a literal copy of the T-Deck's
     screen.

   The cost is real: a second set of expectations has to be re-derived on
   every intentional pixel change, and D4's committed-file format changes. The
   cheap shape — baseline only the screens that actually differ, and state per
   board what the gate covers — is still a cost, and the honest limit is
   unchanged: rendering the variant proves pixels, not that touch input works
   on the kit.

4. **Open question — a board with no trackball must be fully usable by
   touch.** This is larger than the keyboard, and D6 does not settle it. A
   Heltec has a touchscreen and no trackball, so selection movement, scroll,
   focus and every screen that assumes a trackball click need a touch
   equivalent. Already touch-capable today: the PIN numpad
   (`firmware/src/ui/screens/pin_entry.rs`) and Flickable-based scrolling where
   it exists (`admin_menu.rs`, `compose.rs`, `contact_list.rs`,
   `message_view.rs`). Needing verification: the trackball-driven selection and
   focus in `contact_list.rs`, `message_view.rs`, `gps_status.rs` and
   `admin_menu.rs` (the screens that reference the trackball today, plus
   `ui/mod.rs`'s dispatch), the emoji picker grid, and the compose screen with
   a keyboard occupying roughly half of its 240 px height. Until that audit
   exists, "the Heltec UI works" is a claim about pixels, not about
   reachability. Recorded as Open question 4 and R7.

**Implementation status (2026-11-28).** `TextEntry`, `ALL_TEXT_ENTRIES`,
`TextEntry::key`/`as_str`, `BoardProfile::text_entry` and
`BoardVariant::text_entry()` are now in `firmware-core::board`; the profiles
declare `PhysicalKeyboard` for the T-Deck and `OnScreen` for both Heltec memory
flavours. The variant method is the panel qualification D6's table needs: every
non-bare variant returns its profile's declaration, and the bare OLED returns
`None` because it has no Slint UI to draw a keyboard into even though the board
family has no physical keyboard. A change to the profile field therefore
changes what the build-time check compares. `board_diag`'s `profile` line prints `text_entry=…`, and
`firmware/src/ui/screens/mod.rs` has a `const` assertion that the compiled
compose module's exported `TEXT_ENTRY` equals the selected board's
`BoardVariant::text_entry()` — so the profile field is audited against the
module actually linked, not merely recorded. As before, the mechanism remains
compile-time module selection; the field makes that selection checkable on the
host rather than an implicit consequence of a feature name.

**What this does not change.** No T-Deck screen is re-laid-out, no runtime
toggle appears, and no `sdkconfig` moves. `TextEntry` does not become a
`BoardVariant` axis (D2): it does not vary independently of the board, and an
axis would enumerate combinations that are not products. D3's slices are not
re-planned here — the capability and the profile field travel with the leg that
owns `BoardProfile`, and the on-screen keyboard with the second board's
support, which must produce its own baselines before it may claim a working UI
(in the same spirit as D4's prerequisite for the T-Deck).

## T-Deck parity argument

The governing constraint is that the T-Deck must not regress. The argument has
four legs, one per slice.

**Leg 1 — (a) is inert.** The tables are consumed by nothing in `firmware/`.
A wrong value in a table can fail a host test; it cannot change a boot.

**Leg 2 — (b) is output-only.** The dump reads the table and logs. It does not
gate hardware init, does not change ownership, and does not change any pin
configuration. If the dump is wrong, the log is wrong; the device is not.

**Leg 3 — (c) is a pure move.** Same values, same roles, same construction
order, same ownership, same call sites — only the *spelling* of the constants
changes. Two independent artefacts prove it: the before/after pin-map dump
must be byte-identical, and the UI regression gate must be green (same
framebuffers, same markup). Either failing means the slice is wrong, and the
response is to revert the slice, not to patch forward.

**Leg 4 — (d) adds a target; it does not fork the T-Deck.** The T-Deck target
still selects the T-Deck table, and every path that becomes generic is
instantiated with the T-Deck's concrete types. Where a generic path replaces a
concrete one, (b)'s dump and (c)'s gate result are re-run. The new board's
paths are new code under a new target, not edits to the T-Deck's.

What is explicitly *not* changed by any slice: the partition table, the
bootloader, the flash offsets, the 320×240 logical layout, the T-Deck's
`sdkconfig`, or the `hil` build role.

## Risk register

| # | Risk | Why it is physical | Answer | Where |
|---|---|---|---|---|
| R1 | Wrong-board image driven onto the other board's pins | 40 MHz display SPI on pins that are power rails or FEM controls on the other board | compile-time target selection; `Reserved` claims unaddressable; boot-time identity check required before slice (d) ships | D1, D5 |
| R2 | Octal PSRAM mode on a quad board | drives GPIO33–37, which are peripherals there | memory variant axis plus a validation test that rejects the collision on the host | D1, D2 |
| R3 | SX1262 at 22 dBm into an enabled FEM PA | overdrives the front end | `checked_radio_dbm` returns `Err`; high power requires supply + antenna witnesses; `Unknown` FEM fails closed | D1, D5 |
| R4 | GPIO45 strap vs touch INT | boot ROM samples `VDD_SPI`; a wrong level at reset selects the wrong flash voltage | `StrapInput` kind with an input-only handle and a documented reset constraint | D1, D5 |
| R5 | T-Deck regression in the move | the only shipped target | additive slices; dump diff; UI regression gate; revert-on-failure rule | D3, D4 |
| R6 | The board table drifts from the schematic | a plausible table is indistinguishable from a correct one | table is reviewed as data; the dump is the on-device artefact; each claim cites its schematic/datasheet source in a comment | D1, D3 |
| R7 | A touch-only board is unusable on any screen that assumes a trackball | the Heltec ships with no other pointing device, so an unreachable screen is a shipped dead end rather than a cosmetic gap | touch audit before the Heltec UI is claimed usable; the text-entry decision does not cover pointing | D6 |

## Consequences

**Positive.**

- Board facts move from comments and duplicated literals to one reviewable,
  host-tested table per board. The safety hazards become validation tests,
  type-level constraints, or an explicit early boot check, instead of review
  vigilance.
- The second board becomes feasible without touching the UI layout, partition
  table, bootloader or flash offsets — the parts that would make a second
  firmware a project rather than a slice.
- A future board is a table + a profile + driver selection, not a fork of the
  firmware and not a new pile of `#[cfg]`.
- The pin-map dump is an on-device artefact that no host test can provide, and
  the UI gate is executable evidence for the one path the host can actually
  run.

**Negative / what gets harder.**

- A new board now costs more upfront: a table, a profile, a product-matrix
  entry and selection points, instead of editing literals. That is the point,
  but it is real work and the table must be kept true to the schematic.
- Some paths become generic. Monomorphised generics cost compile time and
  code size; trait objects would cost dispatch and move checks to runtime
  (rejected in A1). Either way, signatures become less concrete.
- Board selection becomes a build dimension. CI must cross-compile each target,
  or the unbuilt target rots silently — `check-all-features.sh` has to grow a
  second axis.
- Pin numbers stop being grep-able at the driver. A reader has to follow the
  board table; the dump and the one-canonical-table rule mitigate this, but
  they do not remove the indirection.
- The default target is now a thing that can be changed by accident, so it is
  pinned in one place and asserted by a test.
- If the panel variant has to be runtime-selected (Open question 3), both
  panel-init paths compile into the image and the golden gate must cover
  both.
- The regression gate stops being T-Deck-only (D6). The `ui_sim` rigs gain a
  board selection and the golden baselines gain a per-board set, so every
  intentional pixel change is re-derived per board and D4's committed-file
  format changes. Rendering the Heltec variant proves its pixels, not that its
  touch input works.
- Text entry is no longer a global fact. Anything that assumes a keyboard is
  present becomes conditional on `TextEntry::PhysicalKeyboard`, so one more
  per-board distinction has to be honoured across UI code rather than stated
  once in a comment.

**What stays hard.**

- **Hardware-only verification.** There is no HIL rig for the new board. The
  `hil` feature is a manual real-mesh interop build role for the T-Deck, not a
  rig, and the second board has nothing equivalent. Every claim about the new
  board's pins, panel init, touch mapping and FEM behaviour is a
  schematic/datasheet reading until someone flashes it and reports back.
- **Physical damage is not testable**, only avoidable. A bench test that
  "didn't damage the front end" is not evidence that the next unit is safe.
- **Runtime FEM detection** has no host-verifiable path and no specified
  mechanism yet.
- **T-Deck parity is only as strong as the gate.** D4's coverage gaps are
  inherent to a host-rig gate: four screens have no full-markup copy, runtime
  strings are not traced, and wiring is invisible to pixels.
- **Touch-only usability.** D6 removes the on-screen keyboard question from the
  T-Deck entirely, but it does not make a trackball-less board usable:
  selection movement, focus and scroll still need a touch path that has not
  been audited (Open question 4).

## Alternatives Considered

**A1 — A runtime board trait with per-board driver objects and dynamic
dispatch.** Rejected. The damaging decisions happen before or during boot —
PSRAM mode is an `sdkconfig` choice, pin ownership is fixed by the PCB, and
the panel must be initialised before anything can be drawn — so a runtime
lookup is either unavailable when it is needed or is a guess at the moment it
matters most. It also makes the pin map unverifiable as a whole: a trait object
can only be checked at the call sites that happen to run. Compile-time data can
be exhaustively validated on the host, which is the only place tests execute
here. Dynamic dispatch across the driver graph additionally costs code size
and vtable indirection for a set of boards that is known at build time.

**A2 — A separate crate per board.** Rejected. The differences are small data,
not code: the SoC family, flash layout, panel geometry and the bulk of the
driver stack are shared. Per-board crates would either duplicate the shared
~1.8k board-bound lines (two copies that drift) or force a shared crate anyway
— at which point the per-board crate is a thin table wrapper and the split buys
nothing but a longer build matrix and more places to update on a shared
change.

**A3 — One universal image with a runtime panel probe.** Rejected. It makes
every boot a runtime guess, and the first guess happens before detection:
octal PSRAM is a boot-time mode, and driving the display's SPI at 40 MHz on a
pin that is a rail on the other board is damaging whether or not the probe
eventually succeeds. It also turns a wrong detection from a build failure (one
target, caught in review or CI) into a field failure on every unit. The
shipping story is also worse: a universal image cannot be validated against a
single known configuration, so the regression gate would have to cover the
cross-product.

**A4 — Feature flags only, with no data model.** Rejected. `#[cfg]` branches
in drivers are today's implicit coupling made explicit but not reviewable:
there is no single table to read, no whole-set validation, no dump to diff and
no way to enumerate which pin combinations are reachable. It also reproduces
the failure mode this ADR is written to avoid — a feature combination is a
compile-time fact but not a *checked* one, so an untested combination can
compile and flash. Features remain the selector in D1; what they select is a
table with tests, not a scattering of conditionals.

**A5 — One image carrying both text-entry methods, suppressed at runtime.**
Rejected. The T-Deck's keyboard is better than anything the UI can draw on
320×240 — it has its own backlight and modifier handling — so the toggle's only
reachable effect on the T-Deck would be to turn a good keyboard into a
worse on-screen one, while the dead path still ships in the binary. It also
weakens the parity claim: "the T-Deck UI is unchanged" becomes a statement
about a runtime branch rather than about the binary, and the golden gate would
have to cover a state that no product uses. The test surface doubles with it —
two boards × two input methods — and every combination that is not one of the
two real products is dead configuration that must still be proved not to fire.
A board capability cannot be misconfigured at runtime; a toggle can (D6).

## Open questions

This ADR deliberately does not settle these; each is a hardware/product fact,
not a design preference, and each must be recorded by the implementing leg
before the slice that depends on it ships.

- **Which FEM part is fitted on which board revision.** The pin map and the
  power ceiling depend on it; until it is known, the FEM capability is a
  profile entry with an `Unknown` state and high power fails closed. *(Update
  2026-11-26: the landed tables model `FemKind::{Gc1109, Kct8103L}` and treat
  the fitted part as a runtime detection, with `FemKind::Unknown` failing
  closed. What remains open is mapping a given unit/revision to its part
  without trusting the probe, and whether any further revision exists.)*
- **Whether the second board ships at 22 dBm through the FEM PA or bypassed.**
  This decides whether the shipped configuration uses the high-power path at
  all, and therefore which witnesses the default configuration must carry.
- **Whether panel auto-detection replaces a manual picker in the flasher.**
  A manual picker keeps `BoardVariant` compile-time and small; auto-detection
  makes the panel variant a runtime value and compiles both init paths (see
  Consequences).
- **Whether every screen is usable on a board with no trackball.** D6 settles
  text entry; it does not settle pointing. A Heltec has touch and nothing
  else, so selection movement, scroll, focus and every trackball click need a
  touch equivalent. Known touch-capable: the PIN numpad
  (`firmware/src/ui/screens/pin_entry.rs`) and the Flickable-based scrolling in
  `admin_menu.rs`, `compose.rs`, `contact_list.rs` and `message_view.rs`.
  Unverified: trackball-driven selection and focus in `contact_list.rs`,
  `message_view.rs`, `gps_status.rs` and `admin_menu.rs`, the emoji picker
  grid, and the compose screen with an on-screen keyboard on it. This is a
  prerequisite for claiming the Heltec UI is usable, not a detail of the
  keyboard.

## Out of scope

- Any code, config or build-file change. This ADR is docs-only; D3's slices
  are separate changes.
- A UI layout for the bare-OLED panel variant. Nothing here claims one exists.
- The on-screen keyboard's layout and implementation. D6 records that the Heltec
  gets one and that it is linked only into a build that declares it, not how it
  is drawn.
- Flasher behaviour, including the panel picker question above.
- The FEM detection mechanism and part identification.
- Building a HIL rig for either board. Its absence is recorded as a
  consequence, not scheduled as work here.
- Any change to the T-Deck's partition table, bootloader, flash offsets,
  `sdkconfig`, or the `hil` build role.

## Sources

- `firmware/src/main.rs` — board bring-up and pin literals (GPIO10 rail
  enable; 40/41/38 bus; 9/12/11/16 radio/LCD; 42 backlight; 18/8 I²C; 5/7/6
  buzzer; 3/15/1/2/0 trackball; 4 battery ADC; 43/44 GPS); `UiRuntime`
  construction.
- `firmware/src/ui/mod.rs:746-756` — concrete driver fields (`TDeckDisplay`,
  `TouchDriver`, `KeyboardDriver`, `TrackballDriver`).
- `firmware/src/ui_task.rs:177` — `UiHardware`, the single assembly struct at
  the UI task boundary.
- `firmware/src/radio.rs:75-89` — `PIN_*` constants, including
  `PIN_DIO1 = 45`.
- `firmware/src/ui/display.rs:59-61` — `DISPLAY_WIDTH`/`DISPLAY_HEIGHT`; the
  same file's init history for colour order and inversion.
- `firmware/src/ui/platform.rs:235-261` — GT911 native 240×320 → logical
  320×240 transform.
- `firmware/src/ui/screens/compose.rs:402` — "Physical keyboard is the only
  text-entry path (no on-screen keyboard)", the global assumption D6 makes
  per-board.
- `firmware/src/ui_task.rs:345` — the T-Deck's "running touch-only (no physical
  keyboard)" probe-failure fallback, which D6 does not conflate with a board
  whose declared text entry is `OnScreen`.
- `firmware/src/ui/screens/pin_entry.rs` — the numpad, already driven by
  touch.
- `firmware/src/ui/touch.rs:5-10` — GT911 I²C pin header.
- `firmware/src/battery.rs` — `DIVIDER_RATIO` and the ADC channel type.
- `firmware/Cargo.toml:33-57` — `[[bin]] harness = false`; features
  `default`, `hil`, `diagnostics`.
- `firmware/sdkconfig.defaults` — 16 MB flash, `CONFIG_SPIRAM_MODE_OCT=y`
  (8 MB octal), main-task stack.
- `firmware/partitions.csv` — offsets and the 6 MB factory partition.
- `firmware/.cargo/config.toml` — target triple, `MCU`, IDF version pin.
- `Cargo.toml` — root workspace members, including `firmware-core`.
- `firmware-core/src/lib.rs` — the pure-crate contract and module split.
- `firmware-core/src/board.rs` — the landed board data model (branch
  `board-table`, commit `feec672`): `BoardId`, `MemoryVariant`, `PanelVariant`,
  `BoardVariant`, `Claim`/`Role`/`Kind`, `FemKind`/`FemMode`,
  `BoardProfile::checked_radio_dbm` and the free `checked_radio_dbm`,
  `validate_table`.
- `firmware-core/src/board_diag.rs`, `firmware/src/board_diag.rs` — the
  diagnostics-only `board:` pin-map block and `pinmap=` checksum (branch
  `pin-dump`, commit `a3243d4`).
- `sdkconfig.defaults` (repo root) — the explicitly non-build-consumed
  reference copy, illustrating the copying problem.
- `ui_sim/tests/golden_framebuffers.rs`, `ui_sim/src/golden.rs`,
  `ui_sim/tests/golden/framebuffers.golden` — the golden-framebuffer gate
  (D4); landed on branch `regression-gate` (commit `a4506a9`), not an ancestor
  of `main` in the tree this ADR was revised against.
- `ui_sim/src/golden.rs` (`RIGS`, `GRID_COLS`/`GRID_ROWS`) and
  `ui_sim/tests/golden/framebuffers.golden` — twelve `320x240` expectations,
  none board-keyed (D6's board axis).
- `firmware-core/src/board.rs:1205` — `BoardProfile`, the struct D6 adds
  `text_entry` to; `T_DECK_PLUS_PROFILE` (1357) and `HELTEC_V4_R2_PROFILE`
  (1368).
- `xtask/src/screen_markup_drift.rs` — the markup drift guard (D4), same
  provenance.
