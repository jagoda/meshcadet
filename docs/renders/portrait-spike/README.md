# Portrait spike — 240×320 probe

**Throwaway design probe, not production-ready.** Branch `spike-portrait`
from `heltec-v4` at `8a24e28`. This directory contains only the rendered
evidence and these measurements; it is not a port and must not be merged
into the real screens.

The Heltec V4 + touch kit is physically portrait. This spike reflows the
three most representative screens to a **240×320** logical frame and renders
the current **320×240** layout beside each one.

| Screen | Portrait (240×320) | Current landscape (320×240) |
|---|---|---|
| `contact_list` | [`contact_list.png`](contact_list.png) | [`contact_list-landscape.png`](contact_list-landscape.png) |
| `message_view` | [`message_view.png`](message_view.png) | [`message_view-landscape.png`](message_view-landscape.png) |
| `compose` (OSK open) | [`compose.png`](compose.png) | [`compose-landscape.png`](compose-landscape.png) |

All six PNGs were checked with ImageMagick: portraits are exactly
240×320, landscapes exactly 320×240. Landscape images are the current
screens rendered from the existing promo markup (compose at rest, without
the promo binary's rocket trigger). Portrait images are thin reflows of the
real firmware `slint!{}` blocks; they keep the real `theme.slint`,
`motifs.slint`, `signal_meter.slint`, `battery_indicator.slint`, and the
real on-device bitmap font.

## Method / what “lines changed” means

For each screen, the full `slint!{}` block was copied from
`firmware/src/ui/screens/<screen>.rs`, reflowed, and rendered as a
throwaway host test. All firmware components and behaviour were retained
(tabs, channels, notify comet, ack states, rocket, scroll helpers, picker,
autocomplete, read-only banner, sent latch) so the diff is layout work,
not feature deletion.

The line figures below are a diff of **non-comment, non-blank markup
lines** between the firmware block and the portrait block, excluding the
Rust wrapper and the test harness. “px churn” is the multiset difference of
absolute `\d+px` occurrences: occurrences whose numeric value disappeared
or changed, plus occurrences added. It is a churn count, not a semantic
count; keyboard geometry accounts for most of compose's added literals.

Two deliberate probe substitutions:

- `contact_list` drops the old 320×40 header starfield strip; the
  full-window `SpaceBackdrop` remains, so the header still has stars.
- `compose`'s emoji picker keeps bitmap-font `Text` cells rather than the
  firmware-build-only colour raster pipeline (the same documented
  exemption as `ui_sim::compose_promo`). The picker is closed in the
  screenshot, so this does not affect the PNG.

## Per-screen cost

| Screen | Firmware block (total / non-comment) | Portrait copy (total / non-comment) | Lines added / deleted (total) | px churn (removed + added) |
|---|---:|---:|---:|---:|
| `contact_list` | 523 / 325 | 484 / 333 | +113 / −105 (**218**) | 57→51 px literals; **26 + 20** |
| `message_view` | 548 / 248 | 546 / 251 | +22 / −19 (**41**) | 47→47 px literals; **11 + 11** |
| `compose` | 641 / 320 | 744 / 410 | +117 / −27 (**144**) | 56→90 px literals; **15 + 49** |

### `contact_list` — 218 changed lines

Structural work, not renumbering:

- The single 36 px landscape header row becomes **two 44 px rows**: page
  title + signal/battery + gear, then the Contacts/Groups tab row. This is
  the bulk of the diff (~105 deleted / ~113 added). A single-row header
  would fit (two ~79 px tabs + 44 px gear + status), but leaves no room
  for a page title; that variant would be roughly a 30–40-line diff
  instead.
- `ContactRow` 54→46 px, avatar 36→30 px, row padding 12/8→8/6 px,
  unread badge 20→18 px, and the matching `scroll_selected_into_view`
  constant 54→46 px.
- `Starfield` header strip removed in favour of the full-window
  backdrop; `SpaceBackdrop` overridden to 240×320.

Does not fit at 240 wide: 30-character previews elide noticeably earlier
(“Just spotted a bright pass o…”); the old 320 px starfield strip cannot
be reused unscaled.

### `message_view` — 41 changed lines

The cheapest screen: it is already a vertical stack.

- Header back slab and its balancing spacer 64→44 px. At 240 px, two
  64 px slabs would leave only 112 px for the title; 44+44 leaves 132 px.
- Bubble side gutter 48→28 px; inner bubble padding 20→12 px, so received
  bubbles still have ~180 px of text at the 14 px body size.
- Bottom bar 40→52 px with a 150×44 px Write pill instead of 120×28 px
  (the landscape pill is below the 44 px touch floor).
- All ack states, timestamps, comet, rocket, and scroll helpers retained.

Does not fit at 240 wide: long messages wrap more. Net effect is still
positive: the 320 px height shows **4 of 5** sample messages versus **3
of 5** in landscape (both screenshots are scrolled to the newest message).

### `compose` — 144 changed lines, plus the keyboard

- Header 36→44 px; back and status slabs 36→44 px.
- Action bar 40→44 px; emoji toggle 36×28→44×44 px; Send 80×28→96×44 px,
  radius 14→22 px.
- **New 157 px keyboard sheet = 49.1% of 320 px.** Four rows: three
  QWERTY rows plus a bottom row (`123`, space, `GO`), with `SH`/`DEL`.
- Emoji picker reflowed from 5×58 px columns to 4×56 px (240 px wide),
  height 164→174 px.
- Autocomplete row wrapped in a horizontal `Flickable`; suggestion
  min-width 60→72 px, so all five remain reachable rather than clipping.

Does not fit at 240 wide: **a 10-column QWERTY cannot meet a 44×44 px
touch target.** 10×44 px is 440 px; the actual keys here are 21×34 px.
A 3×4 phone keypad can meet 44 px keys, but needs roughly 220 px of height
(~69% of the screen) or a modal layer. This is the central input finding:
portrait solves the keyboard's *height* problem but not its *width*
problem. Long labels and the read-only banner also get tighter.

## Extrapolation to all nine screens + shared files

Measured three-screen total: **403 changed non-comment markup lines**.
Remaining estimates, easiest → hardest:

| Rank | Screen | Est. changed lines | Why |
|---:|---|---:|---|
| 1 | `message_view` | **41 measured** | Already vertical; only header balance / bubble gutters / bottom bar. |
| 2 | `lock` | 25–50 | Centered overlay; mostly height and 44 px targets. |
| 3 | `pin_entry` | 30–60 | 3×4 keypad gets *bigger* in portrait; mostly recentering and row heights. |
| 4 | `gps_status` | 80–130 | 60 px status rows need label/value stacking or narrower value columns. |
| 5 | `compose` | **144 measured** (+ OSK design) | Root is easy; the OSK and picker/autocomplete width reflow are the work. |
| 6 | `contact_list` | **218 measured** | Stacked header; list rows are otherwise straightforward. |
| 7 | `unprovisioned` | 70–120 | Six `320px` occurrences and full-bleed art; vertical stack otherwise helps. |
| 8 | `splash` | 90–150 | Full-window choreography with a 320×72 horizon asset and absolute `y: 198px`. |
| 9 | `admin_menu` | 200–280 | Eight mixed info/toggle/stepper rows, long labels, 28 px stepper buttons, 82 px literals. |

**Two worst: `admin_menu` and `splash`.**

- `admin_menu` is the densest control surface: 909 lines, 82 px literals,
  eight rows at 40 px with 28 px +/− buttons. At 240 px wide a stepper row
  leaves only ~80 px for labels such as “🔔 Visual notifications”; the
  stepper needs a stacked label/value layout and 44 px controls, which in
  turn reduces how many of the eight rows fit.
- `splash` is full-window art direction, not a list: 320×240 backdrop,
  320×72 `PlanetHorizon` at fixed `y: 198px`, a half-width logo box, radar
  rings, mascot, wordmark, and version line. Portrait needs a new
  240-wide horizon asset (or a deliberate crop), a re-timed vertical
  composition, and the 320-wide motif defaults changed. It may look
  *better* in portrait, but it is the most asset-coupled screen.

Shared files / assets:

| File | Est. change |
|---|---:|
| `theme.slint` | 0–5 lines (tokens only) |
| `signal_meter.slint` | 0–5 lines (fractional geometry already scales) |
| `battery_indicator.slint` | 0–5 lines (fractional geometry already scales) |
| `motifs.slint` | 20–40 lines (`SpaceBackdrop` 320×240, `Starfield` 320×40, `PlanetHorizon` 320×72 defaults/overrides) |
| `starfield_full.png` | regenerate 240×320 (or 320×320 and crop) |
| `planet_horizon.png`, `starfield.png` | 240-wide variants / crops if the motifs are kept |

Rough total: **≈950–1,250 changed non-comment markup lines**, plus one or
two regenerated backdrop/horizon assets. Comments, review, and HIL/touch
testing are extra. That is roughly 2–2.5× the 501 pixel-bearing lines in
the original estimate, because headers, rows, steppers, and the keyboard
are structural rather than renumbering.

## Where portrait is actively better

- **Compose / OSK.** 157 px of keyboard height is available. In 240 px
  landscape a 48% sheet is only 115 px (four rows at ~23 px) and leaves
  only 125 px total for header + draft + action bar — 49 px of draft after
  the 36 px header and 40 px action bar. Portrait keeps 75 px of draft and
  a usable four-row sheet.
- **Message view.** More vertical thread: 4 of 5 sample messages vs 3 of 5
  in landscape, despite narrower bubbles.
- **Contact list.** 5 full rows vs 3.8 in landscape, at a 46 px row height.
- **PIN entry / lock.** 3×4 keypads and centered dialogs gain room; keys
  can grow toward 44 px instead of shrinking.

Where it is worse: `admin_menu`'s long labels/steppers, `splash` and
`unprovisioned`'s 320-wide art, contact previews, and every 320-wide motif
or table. The 240 px width is the binding constraint, not the 320 px height.

## Guards / verification

- No file under `firmware/src/ui/screens/` or `ui_sim/src/` was modified.
  No existing rig was mutated. No golden baseline was updated.
- `cargo build -p ui_sim` — **pass**.
- `cargo test --workspace --locked` — **pass**; this includes
  `xtask::screen_markup_drift` (all bound rigs match firmware) and
  `ui_sim`'s `golden_framebuffers`.
- The throwaway render rigs were test-only (`ui_sim/tests/spike_*.rs`),
  one screen per process, and were intentionally **not committed**: they
  are not in the drift guard's binding table and not in the golden gate's
  `src/bin` map, so neither guard was weakened or bypassed. The committed
  branch is only these six PNGs and this README.
- The six PNGs exist at 240×320 (portrait) and 320×240 (landscape); see
  the table at the top.
