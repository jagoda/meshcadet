# ADR-0018 — Heltec V4 UI Architecture and Orientation Policy: Portrait by Default, Landscape Compose, Shared Components per Frame

- **Status:** Proposed (2026-11-28)
- **Deciders:** Maintainer design review
- **Supersedes (in part):** ADR-0016's Context and §D2 statement that the
  Heltec V4 TFT kit "renders at 320×240 logical after rotation" and that
  "Bootloader, partition table and UI layout are therefore all unchanged". The
  native-geometry half of that claim stands — the kit's panel is 240×320
  native, exactly as ADR-0016 records — but the "no UI re-layout" conclusion
  does not. This ADR replaces it with **shared components, per-orientation
  composition** for the Heltec. ADR-0016's board model, slice ordering, parity
  gate and D6 text-entry decision are unchanged, and this ADR depends on all
  of them.
- **Implements:** ADR-0016 §D2's panel axis and §D6's
  `TextEntry::OnScreen` on the Heltec; ADR-0003's Slint + SoftwareRenderer
  decision, unchanged in its toolkit choice — but its 320×240 line-buffer
  geometry becomes the *widest* frame rather than the only one (§D5, §D8).
- **Depends on:** ADR-0016 §D4's golden-framebuffer gate and markup drift
  guard — the acceptance oracle for every extraction in §D3/§D4. This ADR
  schedules no change to either guard; §D8 records the axis they eventually
  need.
- **Consumes (do not re-derive):** the portrait spike's measurements
  (`docs/renders/portrait-spike/README.md`), the first shared-component
  extraction (`f645ec4`, merged at `3a0c176`), and a throwaway host probe over
  `mipidsi` 0.8.0's `set_orientation` / `fill_contiguous` / `set_pixels`
  path (§D5). That probe is **not in the tree** — no source, no output, no
  capture. Its observations are restated in §D5 at the strength they can
  bear, and §Evidence and reproducibility says for each one what *is*
  committed and what is a single-run observation. Nothing is re-measured
  here.
- **Code:** None. This ADR is docs-only — no firmware, `firmware-core`,
  `ui_sim`, golden baseline, screen, asset or `sdkconfig` change accompanies
  it. Each component extraction and the orientation leg land as their own
  changes.

## Context

### Two devices, two physical frames

|  | T-Deck Plus | Heltec V4 + touch kit |
|---|---|---|
| Physical orientation | landscape, keyboard below the screen | **portrait**, antenna at the top |
| Logical frame today | landscape 320×240 | landscape 320×240 (the slice (d) target) |
| Panel native geometry | 240×320 ST7789V2 | 240×320 ST7789 (same class) |
| Text entry | physical keyboard, ESP32-C3 over I²C | none — the UI draws one (ADR-0016 §D6) |
| Pointing | trackball + touch | touch only |

The Heltec is a physically portrait device. The antenna is at the top, which
is also the better RF position: a hand wrapped around a handheld sits directly
against an antenna placed at the bottom, detuning it. Holding a portrait
device sideways to read a landscape UI is not a neutral act — it is a posture
the board was not built for. And with no keyboard, the screen has to carry the
text-entry surface as well as the conversation (ADR-0016 §D6).

The two panels are the same native geometry; what differs is which frame each
device is built around. `firmware-core` records the native 240×320 and derives
the logical frame from the panel rotation (`PanelProfile::logical_size`,
`firmware-core/src/board.rs:224`), and **both shipped profiles currently
declare `PanelRotation::Deg90`**, i.e. a 320×240 landscape logical frame
(`T_DECK_PLUS_PANEL` at `firmware-core/src/board.rs:235`,
`HELTEC_V4_TFT_KIT_PANEL` at `:284`). The Heltec target exists
(`--features board-heltec-v4`, `firmware/Cargo.toml:79`) and today ships that
landscape frame. This ADR is the policy that changes the Heltec's frame, not a
description of landed code.

### The frames are transposes, not scales

Every layout fact in this UI is bound to one axis. A portrait frame is not a
smaller or larger landscape frame; it is the same pixels with the axes
exchanged, so the composition changes structurally rather than numerically.
A 54 px contact row does not become a 40.5 px row: it becomes a 46 px row with
8 px side padding, 6 px vertical padding, a 30 px avatar and a 46 px scroll
stride. The single 36 px landscape header row becomes two 44 px rows. The
message bubble's 48 px outside gutter narrows to 28 px and its 20 px inner
padding to 12 px. The bottom bar grows from 40 px to 52 px so its Send pill
can reach 44 px.

The portrait spike reflowed three representative screens to 240×320 and
measured the work against the real firmware markup:

| Screen | Changed non-comment markup lines |
|---|---:|
| `contact_list` | 218 (measured) |
| `message_view` | 41 (measured) |
| `compose` | 144 (measured) |
| **Measured three-screen total** | **403** |
| Extrapolated to all nine screens | **≈950–1,250 changed lines**, plus one or two regenerated backdrop/horizon assets |

That figure is the cost of a **full duplicate re-layout**. It is not the cost
of a scale factor, and it is why "make the layout responsive" and "write the
portrait screens" are not two spellings of the same plan.

**The keyboard is the hard measurement.** A 10-column QWERTY at a 44 px touch
target needs 10 × 44 = 440 px of width. At 240 px the spike's portrait
keyboard measured **21×34 px keys** — below any usable target and not the
44 px floor the rest of the UI uses. At 320 px the same 10 columns have
≈32 px per column by arithmetic (320 / 10), before inter-key gaps: still
under 44 px, but a standard key map rather than a different one. The 240 px
width, not the 320 px height, is the binding constraint.

Where portrait is actively better, measured by the same spike: message view
shows 4 of 5 sample messages versus 3 of 5 in landscape; the contact list
shows 5 full rows versus 3.8; PIN/lock keypads and centered dialogs gain
room. Where it is worse: admin-menu labels and steppers, the 320-wide splash
and unprovisioned art, and contact previews (elided earlier). That split is
the reason the policy is per-screen rather than per-device.

### The verified device and its two guards

The T-Deck Plus is the only hardware-verified device, and ADR-0016 §D4 gave
it two guards that exist for exactly this kind of work:

- `ui_sim/tests/golden_framebuffers.rs` renders the twelve gated host rigs,
  each in its own process, and hashes the exact framebuffer bytes against
  `ui_sim/tests/golden/framebuffers.golden`. `UPDATE_GOLDEN=1` is the only
  write path; a normal test run never writes.
- `xtask verify-screen-markup-drift` (`xtask/src/screen_markup_drift.rs`)
  compares each rig's copied `slint!{}` block, after normalisation, against
  its firmware screen. Firmware is the source of truth, and the permitted
  per-rig substitutions are an explicit, finite list that fails when it goes
  stale.

Together they answer two different questions: the golden hash says the rig's
*pixels* did not change; the drift guard says the rig is still a *copy* of the
real screen. This ADR treats both as prerequisites, not as niceties: the
T-Deck's pixel identity is the acceptance criterion for every extraction in
§D3, and the drift guard is the place §D4 deliberately reduces work.

**The first extraction is the worked example.** `ContactRow`
(`firmware/src/ui/contact_row.slint`, 205 lines) and `MessageBubble`
(`firmware/src/ui/message_bubble.slint`, 234 lines) moved the row and bubble
structure into shared components. The two screens changed by **381 lines**
(63 added, 318 removed), and the golden baseline was **not touched**:
`cargo test -p ui_sim --test golden_framebuffers` passes unchanged, with
`contact_list_promo` at `dee9721ec8085b89`, `groups_promo` at
`a4786b65feac27a9` and `message_view_promo` at `08dfd131988d2edb`. The drift
guard still binds both rigs with **no new substitution**, because the screen
and the rig now `import` the same component file
(`firmware/src/ui/screens/contact_list.rs:56`,
`ui_sim/src/contact_list_promo.rs:47`;
`firmware/src/ui/screens/message_view.rs:144`,
`ui_sim/src/message_view_promo.rs:37`).

### What is known about runtime rotation, and how

MADCTL switching works: both orientations have been observed rendering
correctly after a switch on the device — a bench observation from the
`heltec-probe` rotation stage (`firmware/src/heltec_probe.rs:829`), whose
serial capture is not committed (§Evidence and reproducibility). The trap is
in `mipidsi` 0.8's bookkeeping, not in the panel.
`Display::set_orientation` updates `self.madctl` and writes the MADCTL command
(0x36) — and nothing else. `OriginDimensions::size()` still reads
`options.display_size()` from the **build-time** orientation, and
`orientation()` still returns `options.orientation`. Both are stale after the
switch. `fill_contiguous` then intersects the requested rectangle with that
stale bounding box and clips silently.

A throwaway host probe over `mipidsi` 0.8.0 reported the wire traffic for the
three cases. It is not committed, so this table is a **single-run
observation** — rows 1 and 2's *outcome* also follows from the pinned
driver's clipping rule, which is in the tree
(`mipidsi-0.8.0/src/graphics.rs:49-72`; §Evidence and reproducibility):

| Built as | Switch | `size()` / `orientation()` after | Flush request via `fill_contiguous` | Result |
|---|---|---|---|---|
| `Deg90` (landscape) | `Deg0` (portrait) | 320×240 / `Deg90` — **stale** | bottom row of the new frame, y=319, width 240 | **nothing sent**: the row is outside the stale 240-row box |
| `Deg0` (portrait) | `Deg90` (landscape) | 240×320 / `Deg0` — **stale** | bottom row of the new frame, y=239, width 320 | window clipped to the stale 240 columns; the **right 80 columns** are never addressed |
| `Deg90`, no switch | — | 320×240 / `Deg90` | same line via `fill_contiguous` then `set_pixels` | **byte-identical**: same CASET/RASET window, same 640 B of pixel data |

So the rotation itself has been seen to work on the device, while the
**existing flush path is not safe across it** — by the driver's own clipping
rule. That is the trap D5 closes.

## Decision

### D1 — Portrait is the default frame; Compose is the only landscape screen

Every Heltec screen is portrait (240×320) except **Compose**, which is
landscape (320×240) because the on-screen keyboard needs the width (§D6).

**Rotation happens on navigation only — never mid-screen.** A screen is never
live across a rotation, and the user never sees a frame resize under their
finger. The switch is part of the navigation transaction: the outgoing screen
is torn down, the display's MADCTL is switched, the Slint window's size is set
to the incoming frame, and the incoming screen is laid out at that size and
painted cold (§D5). A screen that needs a different frame is a navigation
boundary, not a runtime resize.

This is a policy, not an implementation convenience. It is what lets each
composition be written against one fixed frame and tested as such (D8), and it
is what keeps a partially painted, half-rotated frame from ever existing. The
T-Deck has one frame and is unaffected: "portrait by default" is a Heltec
statement.

### D2 — Shared components, per-orientation composition

The component layer is shared. The arrangement is not.

- **Shared:** `Theme` tokens, motifs, the signal meter, the battery indicator,
  `ContactRow`, `MessageBubble`, and the components that follow them. A
  shared component owns its structure — the avatar/name/preview stack, the
  bubble/ack/timestamp stack — and exposes the geometry, type sizes and
  palette roles as properties. Its defaults are the T-Deck's verified
  landscape values, so a composition that overrides nothing is byte-identical
  to the pre-extraction screen.
- **Per-orientation:** the composition — which rows a header has, whether the
  tabs sit under the title or beside it, what the bottom bar contains, how
  much of the page the keyboard sheet takes, where the action pill sits. Each
  frame's screen owns its own arrangement and its own numbers.

Two reasons, in order of importance:

1. **The frames are transposes.** A "responsive" screen would degenerate into
   two branches *inside* the T-Deck's verified markup. The branch itself is
   cheap; the problem is where it lives. Every future pixel change on the
   verified device would then be a change to code that also serves a device
   with no hardware-verified oracle. Components are shared; arrangement is
   not, so the T-Deck's composition stays a single-path artifact.
2. **The numbers are not derivable from each other.** The spike's measurements
   (§Context) are structural, not proportional. Sharing the component is what
   keeps the *structure* from being written twice; sharing the numbers would
   be false.

Two constraints the composition inherits:

- **The palette is device-independent.** A composition may pick a palette role,
  but the token surface is the same on both frames; a portrait screen does not
  get a second palette (`contact_row.slint`'s palette-role block).
- **Type sizes must be registered.** A portrait composition may pick a
  different size, never an unregistered literal: `theme.slint` pins every
  `size-*` value to a member of `PIXEL_SIZES` in `firmware/gen_emoji_font.c`,
  because the software renderer snaps an unregistered size to the nearest one
  and rescales the glyph (`firmware/src/ui/theme.slint:29-41`). "Per-orientation
  composition" means per-orientation values from the shared scale, not a new
  scale.

Rejected alternatives A (duplicate whole screens) and B (one responsive
layout) are in §Alternatives. The component-module docs already state this
rationale at the source (`contact_row.slint`'s and `message_bubble.slint`'s
"Why this is its own file" sections); this ADR records it as the architecture
decision it has become.

### D3 — The T-Deck stays pixel-identical; the gate is the acceptance criterion

**Every extraction must leave the T-Deck pixel-identical, and the proof is the
golden gate, not an argument.** The first extraction is the evidence, not a
promise: components of 205 and 234 lines, 381 changed lines across the two
screens (63 added, 318 removed), the golden baseline byte-identical, and
`cargo test -p ui_sim --test golden_framebuffers` passing unchanged (§Context).

The acceptance criterion for every subsequent extraction:

1. `cargo test -p ui_sim --test golden_framebuffers` passes **without**
   `UPDATE_GOLDEN=1` and without a diff to `framebuffers.golden`.
2. `xtask verify-screen-markup-drift` passes without a new substitution or
   allow-list entry, unless the composition genuinely differs and the
   substitution is documented in the same change.
3. A golden hash that moves during an extraction is a **failure**, not an
   expectation update. If the pixels really did change, the change is a
   redesign and does not belong in the extraction.

The gate's known limits are ADR-0016 §D4's: it proves the host rigs' pixels,
not the firmware binary; it says nothing about wiring; four screens have no
full-markup rig. Those limits are inherited here and are not narrowed by this
ADR.

### D4 — Shared components shrink the drift-guard's surface

This is a deliberate benefit, not a side effect.

The drift guard exists because a rig's markup is a *copy* of the firmware
screen's markup, and a copy can rot. Once a screen and its rig both `import`
the same component file, they compile the same bytes; there is nothing left to
drift in that component. The guard's import-path rewrite is the only
difference a component instantiation produces, and it is a documented
mechanical rewrite, not a substitution (`xtask/src/screen_markup_drift.rs`).
`verify-screen-markup-drift` therefore has **strictly less to police** as the
extraction proceeds: the shared component bodies leave the comparison
entirely, and what remains is each frame's composition plus the small,
explicit list of per-rig substitutions (backdrop binding, documented
omissions).

The residue is real and stays visible: **arrangement is not shared**, so a
portrait composition and a landscape composition are different markup and
each needs its own binding and its own golden baseline (§D8). What shrinks is
the duplicated *structure*, which is the part that was most expensive to keep
in sync. A future component extraction should be reviewed with this in mind:
removing a duplicated block from a screen and its rig is not just a line-count
win, it is a permanent reduction in what the guard has to compare.

### D5 — Runtime rotation: switch MADCTL, flush with `set_pixels`, never trust the stale box

**The facts.** MADCTL switching works: both orientations have been observed
rendering correctly on the device. `mipidsi` 0.8 leaves
`OriginDimensions::size()` and `orientation()` stale after `set_orientation`,
and `fill_contiguous` clips silently to that stale box — that half is the
pinned driver's own source (`mipidsi-0.8.0/src/graphics.rs:49-72,123-126`,
`src/lib.rs:159-180`). The probe reported the two failure shapes and the one
no-op; it was not committed, so read them as a single-run observation
(§Evidence and reproducibility):

- landscape → portrait: the new frame's bottom row is outside the stale
  240-row box, so **nothing is sent**;
- portrait → landscape: the requested 320-wide row is clipped to the stale
  240-column box, so the **right 80 columns are never addressed**;
- unswitched `Deg90`: `set_pixels` and `fill_contiguous` produce
  **byte-identical** wire traffic — same address window, same 640 B line.

**Decision.** The flush path uses `Display::set_pixels` — which sets the
address window and streams the pixels with no internal clipping. The window is
computed from the active frame by
`firmware_core::ui::flush_window::line_window`, and the property "every dirty
span maps to a window inside that frame" is enforced by that module's
exhaustive host test `every_dirty_span_of_a_320x240_frame_maps_inside_it`
(`cargo test -p firmware-core`). The `debug_assert!(window.is_in_frame(..))` in
`firmware/src/ui/display.rs` only *states* the invariant: `firmware/Cargo.toml`
sets `debug-assertions = false` in `[profile.dev]` (the image-size constraint
documented there) and neither profile enables them, so that assertion fires in
**no firmware profile**. It is documentation for a reader of the flush path,
not a runtime guard. The separate `display_offset == (0, 0)` precondition is
enforced for real, by the `const` assertion beside `TDeckDisplay::new`: a
panel with a non-zero offset is a build failure.

The migration is deliberately separable: because `fill_contiguous` already
*is* `set_pixels` for an area it does not clip (the pinned driver delegates to
it with the same window and the same iterator,
`mipidsi-0.8.0/src/graphics.rs:70-72`), and the two were additionally observed
byte-identical on an **unswitched** `Deg90` display in the one unretained run,
replacing `fill_contiguous` in the two existing flush paths
(`firmware/src/ui/display.rs:447` for the T-Deck and `:624` for the Heltec) is
a no-op for the T-Deck and can land, with the golden gate green, before any
portrait screen exists. Only after that does the runtime switch become safe.
This is the same ordering discipline as ADR-0016 §D3: the behaviour-preserving
move first, held to the gate, then the new capability.

**What the switch obliges, in order:**

1. The outgoing screen is no longer rendered; the switch happens at a frame
   boundary, not between two dirty strips.
2. MADCTL is written for the incoming frame's rotation.
3. The Slint window's size is set to the incoming frame's logical size. The
   adapter's `set_size` dispatches a `Resized` event; `install()` currently
   sets the size once from the compile-time `DISPLAY_WIDTH`/`DISPLAY_HEIGHT`
   (`firmware/src/ui/platform.rs:97`), so a rotation must set it again.
4. The incoming screen is laid out and a full cold repaint is requested. The
   panel's GRAM is fully overwritten by that repaint; no stale frame survives
   because no partial paint is allowed across the switch.

**What else the rotation touches.** The line buffer is sized from
`DISPLAY_WIDTH` (`firmware/src/ui/platform.rs:327`); with two live frames it
must be sized for the **widest** frame (320 px), not the current one. The
logical frame stops being a single compile-time constant on the Heltec
(`firmware/src/ui/display.rs:78-80`), and `PanelProfile::rotation` becomes the
**boot-time default frame** rather than the only frame. That is a data-model
consequence of D1, not a new panel fact: the panel still has one native
geometry (240×320) and one rotation per frame.

**Touch follows the active orientation.** The project's existing rule is that
exactly one stage applies the raw→logical transform, and which stage is a
board fact — `TOUCH_TRANSFORM_STAGE`, implemented by
`firmware-core::ui::chsc6x::TouchTransformStage::to_logical`
(`firmware/src/ui/platform.rs:261-277`). At the time of this decision the
Heltec's transform was a fixed constant chosen for the landscape frame
(`CHSC6X_UI_ROTATION = Chsc6xRotation::Deg270`,
`firmware-core/src/ui/chsc6x.rs:881`), whose acceptance test is the
four-corner tap test. A portrait default and a landscape Compose mean the
transform must select the rotation that matches the active frame, at the
**same single stage**, and each orientation needs its own four-corner tap
test — the acceptance criterion the module already states. This ADR fixes the
rule (one stage, active frame). **Measured outcome:** the four-corner tap
test has now been run in both frames on the Heltec V4 R2 TFT kit — landscape
is correct under `Deg270`, and portrait under the guessed `Deg180` put every
tap on the diagonally opposite target, making the measured selection `Deg0`.
`ui_rotation_for` therefore selects a measured case for each orientation, and
both constants' docs record the provenance. None of that was known at
decision time; the rule is what this ADR settles.

### D6 — Compose gets a landscape 10-column QWERTY

Because Compose is landscape, the standard 10-column QWERTY is available: 320
px of width gives ≈32 px per column by arithmetic, before gaps, and a
standard key map rather than a different one. Portrait does not offer that
choice: at 240 px the same layout measured **21×34 px keys**, and 10 × 44 px
would need 440 px. The choice is therefore not "which keyboard looks better"
but "which keyboard is the familiar one at a usable width".

**Rejected alternative: portrait-only, 6-column layout with 40 px keys.** Six
40 px columns fit 240 px exactly, and the portrait keyboard's height budget is
better (the spike measured 157 px of keyboard sheet in portrait versus a
tighter landscape sheet). It loses because it is an unfamiliar key layout on
the device's primary text surface, while the alternative — a rotation at a
navigation boundary — has been observed clean on the device (§Evidence and
reproducibility). A user who knows a QWERTY keyboard should not have to learn
a six-column one to write a message.

**The accepted cost.** The landscape frame is only 240 px tall, so the
keyboard's height budget is tighter than portrait's; the four-row sheet has to
fit in what the header and action bar leave. That is a constraint on the
on-screen keyboard's design (out of scope here), not a reason to prefer the
six-column portrait layout. The ≈32 px key width is below the 44 px target
that the rest of the UI uses; it is the price of keeping the standard key map,
and it is recorded here rather than rounded away.

### D7 — The admin menu stays portrait, with stacked label/value rows

The admin menu does **not** rotate for width. It stays portrait and reflows
its rows: each row becomes a **stacked label/value** pair rather than a
single-line label and control, and interactive controls grow to the 44 px
target.

The reason is predictability. Rotation is reserved for Compose so that "the
device turns when you write a message" is the only rotation the user ever
learns. Rotating the densest settings screen — the one with the most rows and
the smallest controls — would make rotation a per-screen surprise and would
mean two landscape screens with different layouts.

The cost is recorded rather than hidden: fewer of the eight rows fit at once,
the steppers lose their single-line shape, and the spike estimated 200–280
changed lines for this screen — the largest single-screen reflow, ahead of
`splash`. `admin_menu.rs` is 909 lines with 82 px literals and 28 px stepper
buttons; at 240 px width a stepper row leaves roughly 80 px for labels such as
the visual-notifications label, which is why the label/value stack and 44 px
controls are not optional. The screen is worse in portrait than in landscape;
it is kept portrait because the orientation policy is a product behaviour, not
a per-screen optimisation.

### D8 — The test matrix gains an orientation axis

The current gate has no board or orientation key: `ui_sim`'s `RIGS` is a flat
list of twelve names (`ui_sim/src/golden.rs:85`), the committed baseline is
keyed by rig name with `size = 320x240` per entry
(`ui_sim/tests/golden/framebuffers.golden`), and the block grid is a fixed
8×6 layout whose "40×40 px block" description only holds at 320×240
(`ui_sim/src/golden.rs:128-129, 258-265`).

The matrix gains an **orientation axis**:

- **Portrait rigs and per-orientation golden baselines for the Heltec
  screens** — each Heltec composition is rendered on the host at its own
  frame and hashed against a baseline keyed by screen *and* orientation.
- **The T-Deck's existing landscape baselines stay untouched.** They are the
  regression oracle for D3; adding a Heltec baseline must never regenerate
  them, and `UPDATE_GOLDEN=1` must become a per-(board, orientation) write so
  a Heltec capture cannot silently move a T-Deck expectation.
- **Size cannot be the key.** Compose is 320×240, the same size as the
  T-Deck's frame, so the key has to carry the board and the orientation, not
  the dimensions. ADR-0016 §D6 already established that the gate needs a board
  axis; this ADR adds the orientation dimension within a board.
- **The committed-file format changes.** Each entry gains its orientation (or
  the rig name does), the golden-file parser must accept both frames, and the
  block grid needs a documented per-frame geometry — an 8×6 grid of *40×40*
  blocks is a landscape-only statement.
- **The drift guard's bindings grow for the Heltec compositions.** They do not
  grow for the shared component bodies (D4).

The honest limit is unchanged and inherited: rendering a portrait rig proves
its pixels, not that portrait touch input works, not that the panel switches
MADCTL correctly on real hardware, and not that the firmware binary draws what
the rig draws.

## T-Deck parity argument

The governing constraint is that the T-Deck must not regress. Three legs:

1. **The extraction is a pure reshuffle.** The components default to the
   T-Deck's verified values; a screen that overrides nothing is
   byte-identical. The golden baseline is the proof, and it is re-run for
   every extraction (§D3). A change of pixels is a failure, not an update.
2. **The orientation work is Heltec-only.** The portrait compositions, the
   per-orientation baselines and the rotation policy do not enter the T-Deck's
   markup or its single-frame render path. The T-Deck's frame stays
   `Deg90` 320×240 with `PanelProfile::rotation` unchanged.
3. **The flush migration is byte-identical for an unclipped line.** Routing
   the T-Deck's `flush_line_range` through `set_pixels` produces the same
   address window and the same pixel bytes on an unswitched `Deg90` display:
   the pinned driver already hands an unclipped area to `set_pixels` with that
   window and iterator (`mipidsi-0.8.0/src/graphics.rs:70-72`), the spans the
   T-Deck flushes come from a 320×240 render and are in bounds by
   construction (`firmware/src/ui/platform.rs:320-330,376-380`), and the one
   wire capture taken agreed. So the change that makes rotation safe is a
   no-op for the device that must not move — mechanically, and observed once
   (§Evidence and reproducibility).

What is explicitly *not* changed on the T-Deck: its 320×240 layout, its
`PanelProfile`, its golden baselines, its screen modules' arrangement, or its
`TextEntry::PhysicalKeyboard` path (ADR-0016 §D6).

## Evidence and reproducibility

This ADR's claims are not all the same strength, and before this section
several of them were worded as if they were. The tags below are local to this
document — the behaviour-claim analogue of `docs/perf/ui-perf-baseline.md`
§0's timing legend:

| Tag | Meaning |
|---|---|
| **`[IN-TREE]`** | Re-derivable from a committed file. The `path:line` is given, and checking it needs no hardware, no probe and no prior run. |
| **`[SINGLE-RUN, not retained]`** | Observed once during this ADR's design work, on an instrument whose source and output were never committed. Restated at the strength it can bear: *someone saw this*, not *this is a result*. It cannot be re-derived from the repo, and the repo cannot point at it. |
| **`[HOST]`** | Reproducible by a committed test or bench on an x86-64 host (the tag `docs/perf/ui-perf-baseline.md` §0 already uses). Where no such test exists, the tag names what *would* be one. |
| **`[HARDWARE]`** | Decidable only on the board. The committed `heltec-probe` rotation stage is the instrument; the reading is a bench run. |

Driver citations below name the crate root (`mipidsi-0.8.0/src/…`) rather than
a repo-relative path because `mipidsi` is a registry dependency, not vendored
source: the pin is `firmware/Cargo.lock:3154-3160` (0.8.0), and `cargo fetch`
materialises exactly that copy. A citation into it is checkable at the pinned
version.

### Claim 1 — `fill_contiguous` clips to the stale box

**The claim (§Context, D5).** After `Display::set_orientation`, `mipidsi` 0.8
leaves `OriginDimensions::size()` and `orientation()` at their build-time
values, and `fill_contiguous` intersects the requested rectangle with that
stale box. So landscape→portrait sends **nothing** for the new frame's bottom
row, and portrait→landscape clips the 320-wide row to the stale 240 columns —
the **right 80 columns are never addressed**.

**In the tree — `[IN-TREE]`, the mechanism.** The clipping rule is a few dozen
lines of pinned driver source:

- `mipidsi-0.8.0/src/lib.rs:174-180` — `set_orientation` updates the driver's
  own `madctl` copy and writes the command; it never touches `options`.
- `mipidsi-0.8.0/src/lib.rs:159-161` — `orientation()` returns
  `self.options.orientation`, the builder's value.
- `mipidsi-0.8.0/src/graphics.rs:123-126` — `size()` returns
  `self.options.display_size()`, likewise the builder's value.
- `mipidsi-0.8.0/src/graphics.rs:49-72` — `fill_contiguous` intersects the
  area with `self.bounding_box()`; an empty intersection returns `Ok(())`
  having written nothing (`:53-57`), and a partial one narrows `ex`/`ey` to
  the intersection (`:63-67`) before streaming only the intersection's pixel
  count.
- `mipidsi-0.8.0/src/lib.rs:225-240,298-316` — `set_pixels`, the path D5 moves
  to, is `set_address_window` plus `write_pixels`; `set_address_window`
  applies display offsets and does **no** display-size clipping.

The committed instrumentation logs the verdict that rule implies, but it
computes the verdict from geometry rather than observing bytes:

- `firmware/src/heltec_probe.rs:942-968` (`probe_trap`) reads
  `display.bounding_box()`, computes
  `would_clip = area.intersection(&stale).bottom_right().is_none()`, then
  makes the `fill_contiguous` call anyway — "the code path being described is
  the code path that ran" — and logs the result.
- `firmware-core/src/heltec_probe.rs:930-975` — `RotationTrap` and
  `format_rotation_trap`, i.e. the `rotation trap direction=… area=…
  stale_bound=… would_clip=… production_flush_safe=…` line.
- `firmware-core/src/heltec_probe.rs:999,1003-1023` — the summary field
  `fill_contiguous_would_clip`, printed as `rotation …
  production_flush_safe=` in the one-line summary.
- `firmware-core/src/heltec_probe.rs:1692` —
  `rotation_trap_states_the_production_flush_verdict`, which pins that line's
  *shape* for a clipped trap and an in-bounds one. It is a formatter test: it
  never drives `fill_contiguous`, so it cannot confirm the driver's rule —
  only that the probe prints the verdict it computed.

The committed probe exercises one direction and one row.
`firmware/src/heltec_probe.rs:882-886` follows the landscape→portrait switch
with a single `(0, 240, 240, 1)` trap: the first row below the stale 240-row
box, which is the minimal witness (the throwaway probe used the bottom row,
y=319 — same rule, larger area). The portrait→landscape mirror is stated in
the rotation stage's doc comment (`:823-825`: "the reverse direction loses the
right 80 columns instead") and is not probed by the committed build.

**Not retained — `[SINGLE-RUN, not retained]`.** The three-case *wire*
comparison — the `CASET`/`RASET` endpoints and the payload bytes the driver
actually emitted for each case — came from a throwaway host probe over
`mipidsi` 0.8.0. Its source, its output and the run itself were never
committed, and no hardware `probe: rotation` capture is in the tree either.
The table in §Context and the three bullets in D5 are a restatement of one
observation. Their *outcome* follows from the driver source above; their
*dimensions* — which row, which 80 columns, 640 B — do not.

**Reproduction — `[HARDWARE]`.** The committed probe is the instrument:
`firmware/scripts/build-heltec-probe.sh --flash` builds the `heltec-probe`
firmware under the quad-PSRAM overlay and flashes it. Its rotation stage then
prints, for the panel on its own SPI3 wiring:

```text
probe: rotation post_switch size=320x240 orientation=Deg90 … matches_target=no
probe: rotation trap direction=landscape_to_portrait area=0,240 240x1 stale_bound=0,0 320x240 would_clip=yes production_flush_safe=no
probe: rotation … fill_contiguous_would_clip=yes production_flush_safe=no
```

`matches_target=no` is the stale state itself, read back through the
driver's own `size()`/`orientation()` accessors, and `would_clip=yes` is the
geometry-derived verdict for the line production would send — on the device,
against the device's real `bounding_box()`. To see bytes rather than a
verdict, tap SPI3 (SCK 17, MOSI 33, CS 15, DC 16; `probe: panel wire` prints
the same numbers) and count the payload between `RAMWR` and the next command.
For the portrait→landscape direction, add the mirror `probe_trap` call after
the switch back — `firmware/src/heltec_probe.rs:884` is the shape to copy.
That is a change to the probe, not to production code.

### Claim 2 — `set_pixels` is byte-identical to `fill_contiguous` when nothing clips

**The claim (D5's separability argument, parity leg 3).** On an unswitched
`Deg90` display, one line through `fill_contiguous` and the same line through
`set_pixels` produce identical wire traffic — same address window, same 640 B
of pixel data. D5 leans on this to land the migration as a T-Deck no-op
before any portrait screen exists.

**In the tree — `[IN-TREE]`, and this part is exact.** The pinned driver does
not implement a second path:

- `mipidsi-0.8.0/src/graphics.rs:70-72` — when `&intersection == area` (no
  edge overlaps the framebuffer), `fill_contiguous` calls
  `self.set_pixels(sx, sy, ex, ey, take_u32(colors, count))`: the same
  function, the same four window bounds, the same iterator. The clipping
  branch runs only when the area is *not* contained.
- `mipidsi-0.8.0/src/lib.rs:225-240` — `set_pixels` is `set_address_window`
  followed by `model.write_pixels`, with nothing interposed.
- `firmware/src/ui/display.rs:447-466,624-643` — both `flush_line_range`s
  build a one-row `Rectangle` for the dirty span and hand it to
  `fill_contiguous`, so a full-width in-bounds line takes exactly that
  `intersection == area` branch.
- `docs/perf/spi2-arbitration-r1.md:245-249` — the static call chain
  `fill_contiguous` → `set_pixels` → `ST7789::write_pixels` →
  `display-interface-spi::send_data`, traced from source at the pinned
  versions.
- `ui_perf/tests/flush_line_alloc.rs:145-186` — host parity between the **old**
  (collect-into-`Vec`) and **new** (iterator-direct) flush paths:
  byte-identical pixel streams, plus the per-line allocation count. **This is a
  different claim**, and this ADR previously let it stand in for the wire
  comparison: it shows the conversion/buffering change preserved the stream
  both paths hand to the *same* API. It says nothing about `fill_contiguous`
  versus `set_pixels`.

So what is `[IN-TREE]` here is strong but narrower than the claim as it was
worded: for any area the driver does not clip, `fill_contiguous` *is*
`set_pixels` — by delegation, not coincidence. What the tree cannot show is
the emitted bytes for the T-Deck's own lines.

**Not retained — `[SINGLE-RUN, not retained]`.** The comparison itself: same
`CASET`/`RASET` window, same 640 B, run once through the same throwaway host
probe. Not committed; not re-runnable from the repo.

**Reproduction — `[HOST]`, described here and not implemented.** This one is
closable on a host, and no such test exists today. In prose: a test that
constructs a `mipidsi` `Display<ST7789>` over a **recording `display-interface`
mock** — a `WriteOnlyDataCommand` that appends every command and data frame to
a buffer, plus a no-op reset `OutputPin` and a no-op delay — built the way
`firmware/src/ui/display.rs:196-205` builds the real one (`display_size(240,
320)`, `Deg90`). The recording is cleared after `Builder::init`, whose init
commands are not the subject. Then, for one 320-pixel RGB565 row, the test
drives the row through `fill_contiguous(&Rectangle::new(…, 1 px tall …),
pixels)` and through `set_pixels(0, y, 319, y, pixels)`, and compares the two
recordings byte for byte: command bytes, `CASET`/`RASET` endpoints, and the
640 B `RAMWR` payload. Extended across the switch, the same recorder
reproduces claim 1: after `set_orientation`, the portrait bottom row records
**no** frames at all, and the 320-wide landscape row records a column window
ending at 239 with a 480 B payload. Such a test would need `mipidsi` and
`display-interface` as host-side dev-dependencies; today both are
firmware-only (`firmware/Cargo.toml:131,137-138`).

**Should it be added? My judgement: no — not for this ADR, and not before the
migration.** Four reasons, in order of weight:

1. **The comparison is only meaningful while both paths exist.** D5 migrates
   both flush paths to `set_pixels`. Afterwards the test would pin a code path
   this firmware no longer calls, against a lockfile-pinned dependency — a
   monument to a retired defect, not a guard.
2. **It tests a third party's internals at one version.** The delegation is
   the 24 cited lines, cheaper to check than a recorder is to keep working;
   the lockfile already makes a change to it a deliberate edit, which is the
   protection a test would add.
3. **It cannot test what the decision rests on.** No host test observes the
   ST7789's response to MADCTL — that is `[HARDWARE]`, and it stays the
   probe's job. The recorder would close the weakest of the three evidential
   gaps, not the one the decision turns on.
4. **The new path deserves a different test, shipped with the migration.**
   What is worth committing is (a) the window the adapter computes is always
   inside the active frame — the property the D5 `debug_assert` names, already
   enforced host-side by `firmware_core::ui::flush_window`'s exhaustive test
   over `line_window`/`is_in_frame` — and (b) for the unswitched `Deg90` case,
   a full-width line's `set_pixels` window equals the window `fill_contiguous`
   produced before the change. That guards **our** code, not the driver's
   clipping rule.

Two conditions flip that answer, and they are easy to state: if the two paths
must coexist longer than one change (a phased migration, or a Heltec-only
flush while the T-Deck keeps the old one), or if the `mipidsi` pin moves. In
either case the comparison becomes load-bearing for more than a single commit,
and the recorder should be committed *before* the second path lands.

### Claim 3 — the extraction's numbers, which are re-derivable

This is what the rest of this ADR should look like.

- **The golden baseline was not touched.** `framebuffers.golden` has exactly
  one commit in its history — the gate's own introduction, `a4506a9` — so no
  extraction moved it: `git log --oneline --
  ui_sim/tests/golden/framebuffers.golden` returns that line and nothing else.
  The three hashes this ADR quotes are the committed ones, at
  `ui_sim/tests/golden/framebuffers.golden:46` (`contact_list_promo`,
  `dee9721ec8085b89`), `:56` (`groups_promo`, `a4786b65feac27a9`) and `:86`
  (`message_view_promo`, `08dfd131988d2edb`). Re-running `cargo test -p ui_sim
  --test golden_framebuffers` without `UPDATE_GOLDEN` is the same statement in
  executable form.
- **The line counts.** `git show --numstat f645ec4` over the two screens gives
  41 added / 119 removed for `contact_list.rs` and 22 / 199 for
  `message_view.rs` — 63 added, 318 removed, **381 changed**, the figure
  §Context, §D3 and §Alternatives quote. The components that commit created
  are 205 + 234 = 439 lines (`contact_row.slint`, `message_bubble.slint`).

Each fact is one command away, and neither needs a bench, a date or a reader's
trust.

The portrait spike's measurements sit in the same class even though the spike
was throwaway: its numbers and its six rendered PNGs were committed
(`docs/renders/portrait-spike/README.md:50-57,100-116`), so a reader can check
each figure against the record even though the render rigs cannot be re-run.
That is the distinction this section draws — "the instrument was thrown away
after recording the result" is survivable, because the record survives it;
"the result was thrown away with the instrument" is what D5's three bullets
used to be.

## Consequences

**Positive.**

- The T-Deck's verified markup stays single-path. Portrait is composition, not
  a second branch inside the only hardware-verified screen set.
- Each component is implemented once and tested on both frames; the structure
  cannot drift between portrait and landscape because there is only one copy
  (D4).
- The first extraction already passes the gate — `framebuffers.golden` is
  unchanged since the gate landed and its three affected hashes match
  (§Evidence and reproducibility) — so the pattern has an executable precedent
  rather than a plan.
- The runtime rotation trap is closed before the portrait leg can hit it, and
  the fix is a T-Deck no-op for the lines it touches: the driver's unclipped
  delegation, plus one wire observation (§D5, T-Deck parity argument leg 3).
- The orientation policy is learnable: portrait everywhere, landscape only for
  writing a message, rotation only at a navigation boundary.

**Negative / what gets harder.**

- **Two arrangements to maintain, but only one implementation per component.**
  The composition layer is written twice (portrait and landscape), and the
  numbers are chosen twice. The structure, palette and type scale are not.
- **The orientation switch is a cold repaint.** A full frame is 240 × 320 × 2
  = 153,600 bytes; at 40 MHz that is ≈30.7 ms of pure SPI payload
  (`docs/perf/ui-perf-baseline.md:314`), and the estimate with per-line address
  windows and per-chunk bus re-arbitration is **≈32–34 ms**. It appears on
  navigation only, never mid-screen, so it is a navigation latency (and a
  visible full-frame transition), not a per-frame cost.
- **The simulator must gain a board/orientation axis** (D8): two baseline
  sets, per-orientation `UPDATE_GOLDEN=1`, a committed-file format change, and
  per-frame block-grid geometry. Every intentional pixel change is re-derived
  per orientation.
- **The Heltec's logical frame stops being a compile-time constant.** The
  window size, the flush window and the line buffer become per-frame facts;
  the line buffer must be sized for the widest frame. `PanelProfile::rotation`
  becomes a boot-time default rather than the only frame.
- **Touch has two orientations to verify.** Each needs its own four-corner tap
  test, and the single-stage transform rule must hold for both. Both are now
  measured on the Heltec V4 R2 TFT kit: landscape `Deg270` (correct as
  shipped), portrait `Deg0` (the `Deg180` guess was 180° off). The
  single-stage rule holds in both frames.
- **Portrait is worse where 240 px width binds:** fewer admin rows, earlier
  elision in contact previews, and the splash/unprovisioned 320-wide art needs
  a new 240-wide asset or a deliberate crop (Open question 2).
- **A second set of compositions can drift in arrangement.** The gate covers
  the rigs it has; a portrait screen with no portrait rig is as unguarded as
  the four screens ADR-0016 §D4 already lists.

**What stays hard.**

- **Hardware-only verification.** The gate renders host rigs, not the firmware.
  MADCTL switching, panel timing, and the 32–34 ms estimate as a real
  stopwatch reading remain device predicates. (The touch rotation is now
  measured in both frames — see D5 and the two `chsc6x` constants.) For the
  rotation half the instrument is already written: the committed `heltec-probe`
  rotation stage logs the stale facts and the trap verdict (§Evidence and
  reproducibility) — it is a run, not a citation, that is missing.
- **The RF argument is physical.** Antenna position and hand proximity are not
  testable in this repo; the policy rests on the device's physical design, not
  on a measurement.
- **The keyboard trade is ergonomic, not geometric.** ≈32 px keys in landscape
  are a deliberate compromise; whether the four-row landscape sheet is
  comfortable is a hardware finding, not a pixel test.
- **The splash is the most asset-coupled screen.** A portrait splash may look
  better, but it needs new art direction (or a crop), and the spike could only
  estimate its cost.

## Alternatives Considered

**A — Duplicate the entire screens per orientation.** Rejected. The spike
measured ≈950–1,250 changed non-comment markup lines for a full duplicate
re-layout, plus regenerated backdrop assets. That is the smaller problem. The
real cost is that every screen then exists twice with no shared bytes: a
behaviour fix, a new state, or a colour change must be made in both copies,
and the drift guard has to police every duplicate rather than a shared
component body. The extraction already showed the cheaper shape: the first
extraction moved the row and bubble structure into 439 lines of shared
components, cut 318 lines of duplicated markup out of the two screens (381
changed lines in total), and shrank the drift-guard surface at the same time
(§D3, §D4).

**B — One responsive layout with `width > height` branches.** Rejected. The
frames are transposes, not scales: a responsive screen would become two
branches inside the T-Deck's verified markup, and every branch is a place the
portrait case can change the landscape case's pixels. That concentrates risk
on the only hardware-verified device and replaces an executable boundary (two
compositions, each laid out against one frame) with a runtime predicate. The
keyboard measurement makes the point concretely: at 240 px no branch can make
a 10-column 44 px QWERTY fit, so the "responsive" version is two different
keyboards anyway — it just hides the fact inside one screen.

**C — Stay landscape and hold the device sideways.** Rejected on both physical
grounds. The antenna is at the top of the board for a reason: a hand around
the bottom of a handheld detunes an antenna placed there, so turning the
device to read a landscape UI puts the antenna in the grip. And the device has
no keyboard; a portrait touch device held sideways makes every touch target a
rotated rectangle under the thumb, and the on-screen keyboard the device
depends on would have to be laid out in the wrong frame. The RC/ergonomic cost
is not repaid by avoiding a navigation-time rotation.

## Open questions

- **Whether any screen besides Compose genuinely needs landscape.** Compose is
  settled by the keyboard width. The plausible next candidate is `admin_menu`,
  the densest surface and the one where 240 px hurts most; D7 keeps it portrait
  for predictability, but that is a product judgement that can be revisited
  with a portrait build in hand.
- **Whether the splash uses portrait art or a deliberate crop.** The existing
  splash is full-window landscape art direction: a 320×240 backdrop and a
  320×72 `PlanetHorizon` at a fixed `y: 198px`. Portrait needs a 240-wide
  horizon asset or a deliberate crop, and the spike flags this as the most
  asset-coupled reflow after `admin_menu`. Not decided here.
  **Resolved in the portrait splash leg (see
  `docs/renders/portrait-screens/README.md` §"Art strategy" and
  `firmware/src/ui/screens/splash_portrait.rs`): a mix.** The full-window
  starfield backdrop is reused (uniform procedural noise, already drawn at
  240×320 by every portrait screen, and regenerating it natively would cost
  ~300 KB of embedded texture), while the horizon is a new native 240×72
  asset generated by a sibling function in `generate_assets.py` — neither a
  crop (which moves the arc's crest off-centre) nor a stretch (which changes
  the limb's curvature). The unprovisioned screen needed no new art. The
  decision moved no T-Deck pixel: only the landscape screens' untouched
  modules and the Heltec-selected compositions changed.
- **What the transition looks like if a future screen must rotate mid-flow.**
  Today's rule forbids it: rotation happens only at navigation boundaries, so
  there is no transition to design. If a future flow needs both frames without
  a navigation boundary — a modal, a split view, a keyboard that opens over a
  portrait screen — the policy has to name the transition, the frame-size
  ordering, and the touch transform for the intermediate state. That is a new
  decision, not an implementation detail of this one.

## Out of scope

- Any code, config, screen, asset or golden-baseline change. This ADR is
  docs-only; each extraction and the orientation leg are separate changes.
- The on-screen keyboard's layout, key geometry and interaction. D6 records
  which frame it lives in and why, not how it is drawn.
- The splash's portrait artwork (Open question 2).
- The touch driver's per-orientation transform implementation and calibration;
  D5 records the obligation and the acceptance test, not the code.
- Performance tuning beyond the cold-repaint estimate in §Consequences.
- The rest of ADR-0016's board model, slice ordering, power work and flasher
  behaviour.
- A UI for `PanelVariant::Bare` (the SSD1306 OLED has no Slint UI at all,
  ADR-0016 §D2/§D6).

## Sources

- `docs/adr/0016-board-abstraction.md` — §Context (native 240×320, the
  "no re-layout" claim this ADR narrows), §D1/§D2 (board and panel axes), §D3
  (slice ordering), §D4 (golden gate and drift guard), §D6 (text entry,
  `TextEntry::OnScreen`, the board axis the gate needs).
- `docs/adr/0003-ui-toolkit.md` — the Slint + SoftwareRenderer stack, the
  320×240 line-buffer geometry, and the host-sim verification posture.
- `docs/renders/portrait-spike/README.md` — the three-screen reflow
  measurements (218 / 41 / 144 lines, 403 measured, ≈950–1,250 extrapolated),
  the 21×34 px portrait keyboard, the 157 px portrait keyboard sheet, and the
  per-screen worse/better lists. The six PNGs beside it are the rendered
  evidence.
- `firmware/src/ui/contact_row.slint` (205 lines) — shared row structure,
  T-Deck-default geometry, palette/type-scale contracts, and the transpose
  rationale in its module doc.
- `firmware/src/ui/message_bubble.slint` (234 lines) — shared bubble structure,
  gutters-as-max-width, tri-state ack, and the same rationale.
- `firmware/src/ui/screens/contact_list.rs:56`,
  `firmware/src/ui/screens/message_view.rs:144` — the screens' component
  imports.
- `ui_sim/src/contact_list_promo.rs:47`,
  `ui_sim/src/message_view_promo.rs:37` — the rigs' imports of the same files
  (the drift guard's only remaining difference is the import path).
- `ui_sim/tests/golden_framebuffers.rs`,
  `ui_sim/tests/golden/framebuffers.golden`, `ui_sim/src/golden.rs:85,128-129,
  258-265` — the twelve-rig flat list, the per-rig `size = 320x240` baseline,
  the fixed 8×6 block grid, and the update path this ADR's D8 extends.
- `xtask/src/screen_markup_drift.rs` — the markup drift guard, its normalisation
  and its documented per-rig substitutions; the shared-component paragraph in
  its module doc.
- `firmware/src/ui/display.rs:78-80` (`DISPLAY_WIDTH`/`DISPLAY_HEIGHT` from
  `PANEL.logical_size()`), `:447` (T-Deck `flush_line_range` via
  `fill_contiguous`), `:624` (Heltec `flush_line_range` via
  `fill_contiguous`).
- `firmware/src/ui/platform.rs:93-97` (platform install, one fixed window
  size), `:261-277` (`dispatch_touch`, `TOUCH_TRANSFORM_STAGE`, logical frame),
  `:327` (`DISPLAY_WIDTH`-wide line buffer).
- `firmware-core/src/board.rs:132` (`PanelRotation`), `:205` (`PanelProfile`),
  `:224` (`logical_size`), `:235` (`T_DECK_PLUS_PANEL`, `Deg90`), `:285`
  (`HELTEC_V4_TFT_KIT_PANEL`, `Deg90`, native 240×320, the measured
  `Inverted`/`Rgb` colour chain, and the measured touch rotation for both
  frames).
- `firmware-core/src/ui/chsc6x.rs:881,900,909` — `CHSC6X_UI_ROTATION =
  Deg270` (the landscape alias), `CHSC6X_PORTRAIT_UI_ROTATION = Deg0`, and
  `ui_rotation_for` selecting between them; both constants' docs record the
  four-corner tap-test provenance (landscape passes, the portrait half-turn
  guess was 180° off).
- `firmware/src/ui/theme.slint:29-41` — the `PIXEL_SIZES` sync invariant that
  bounds a portrait composition's type-scale choices.
- `firmware/src/ui/screens/admin_menu.rs` (909 lines) and
  `firmware/src/ui/screens/splash.rs` (650 lines) — the two densest/most
  asset-coupled reflows; `firmware/assets/space/planet_horizon.png` (320×72)
  is the landscape horizon asset Open question 2 concerns.
- `firmware/Cargo.toml:79` — the `board-heltec-v4` target feature (slice (d))
  that this ADR's policy applies to; `firmware/Cargo.toml:131` and
  `firmware/Cargo.lock:3154-3160` — the `mipidsi` 0.8.0 pin whose
  `set_orientation`/`fill_contiguous` behaviour D5 records.
- `firmware/src/heltec_probe.rs:821-1000` — the rotation stage: the asymmetric
  reference frame, the live `set_orientation`, the stale-fact logging, the
  `fill_contiguous` trap probe (`probe_trap`, `:942-968`) and the `set_pixels`
  repaints. The instrument behind every device observation in D5.
- `firmware-core/src/heltec_probe.rs:797-1030` — `RotationFacts`,
  `RotationTrap` (`stale_bound`, `would_clip`, `production_flush_safe`),
  `RotationSummary.fill_contiguous_would_clip` (`:999`) and their formatters;
  `:1692` — the formatter test that pins the trap line's shape.
- `docs/perf/spi2-arbitration-r1.md:245-249` — the static call chain the flush
  path rides (`fill_contiguous` → `set_pixels` → `ST7789::write_pixels` →
  `display-interface-spi::send_data`), traced from source at the pinned
  versions.
- `ui_perf/tests/flush_line_alloc.rs:145-186` — host parity between the old and
  new flush paths (byte-identical pixel streams, zero per-line allocation). A
  narrower claim than D5's, and §Evidence and reproducibility says why.
- `firmware/scripts/build-heltec-probe.sh` — the build/flash path that
  produces a `probe: rotation …` capture, i.e. how the device observations in
  D5 are re-made.
- `docs/perf/ui-perf-baseline.md:314` (§4.1's ~30.7 ms full-window
  navigation paint) and its §11 correction history — the payload floor behind
  the ≈32–34 ms cold-repaint estimate.
- `firmware/gen_emoji_font.c` — `PIXEL_SIZES`, the registered type scale both
  frames must draw from.
