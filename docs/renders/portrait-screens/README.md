# Portrait screens — Heltec 240x320 arrangements

The Heltec WiFi LoRa 32 V4 + TFT kit is physically **portrait 240x320**; the
T-Deck Plus is landscape 320x240. ADR-0018 makes portrait the Heltec's default
frame with Compose as the one landscape screen, and keeps the two frames as
**per-orientation compositions over a shared component layer** rather than one
responsive layout.

This directory is the review artifact for the portrait leg: each PNG is
rendered from the **real firmware markup** (the `ui_sim` rig that
`xtask verify-screen-markup-drift` binds to the screen file), at the real
240x320 frame, through the real on-device bitmap font.

## Regenerating

One screen per invocation — Slint allows one `Platform` per process:

```sh
for screen in message_view admin_menu gps_status pin_entry lock splash unprovisioned; do
    cargo run -p ui_sim --bin portrait_capture -- "$screen"
done
```

`ui_sim/src/bin/portrait_capture.rs`'s module doc explains why this binary is
not named `*_render` and why it is allow-listed (with a reason) in
`ui_sim::golden`'s `every_render_binary_has_a_golden_rig` test instead of being
silently outside the pixel gate.

## The renders

| Screen | Render | Firmware module (Heltec) | Landscape module (T-Deck) |
|---|---|---|---|
| Message view | [`message_view.png`](message_view.png) | `screens/message_view_portrait.rs` | `screens/message_view.rs` |
| Admin menu | [`admin_menu.png`](admin_menu.png) | `screens/admin_menu_portrait.rs` | `screens/admin_menu.rs` |
| GPS status | [`gps_status.png`](gps_status.png) | `screens/gps_status_portrait.rs` | `screens/gps_status.rs` |
| PIN entry | [`pin_entry.png`](pin_entry.png) | `screens/pin_entry_portrait.rs` | `screens/pin_entry.rs` |
| Lock | [`lock.png`](lock.png) | `screens/lock_portrait.rs` | `screens/lock.rs` |
| Splash | [`splash.png`](splash.png) | `screens/splash_portrait.rs` | `screens/splash.rs` |
| Unprovisioned | [`unprovisioned.png`](unprovisioned.png) | `screens/unprovisioned_portrait.rs` | `screens/unprovisioned.rs` |

### What each arrangement does

- **Message view** — 44px `StatusBar`, 28px bubble gutters with 12px inner
  padding (`MessageBubble` overrides), 52px bottom bar holding a 150x44 Write
  pill. The landscape 120x28 pill was under the 44px touch floor.
- **Admin menu** (ADR-0018 D7) — every row is `SettingsRow { stacked: true }`:
  label over a right-aligned control cluster, 72px per row, steppers at 44x44
  instead of 28x28. Eight rows are 576px in a 276px viewport, so **3.8 rows are
  visible instead of 6.9** — the recorded cost of the stacking.
- **GPS status** — the rows were already a label-over-value stack, so this is a
  numbers reflow: 60px rows (76 for the three-line time-sync row), 20px icons,
  and `value-elide` on, because `"48.117300, 11.516667 (age 42s)"` needs ~250px
  and the 240px frame leaves ~194px beside the icon column. A fresh fix fits.
- **PIN entry** — 44px keys (the touch floor the landscape frame cannot afford)
  laid out at ~51px rows and 72px columns, a 40px dot row with 22px dots, and a
  44x44 cancel target. Nothing on the screen is under 44px.
- **Lock** — the same keypad geometry as PIN entry; the D4 backoff countdown
  fills the pad's stretched allocation, so both lockout states fill the frame.
  No cancel affordance (D7), and the waiting-message badge is a 44x24 pill.
- **Splash** — the landscape reading order transposed, not re-ordered: rings +
  radio glyph in the left half of a 104px logo area, the Cadet in the right
  half, the 22px wordmark under them, then the version line as a **footer**
  above the horizon band (the extra 80px of height is spent as a deliberate
  gap, not as more rows). The ripple is **re-timed**, not re-scaled: the ring
  keeps its 90px end diameter and stretches 850ms -> 1000ms so its
  frame-relative expansion rate matches the landscape composition's, which
  makes one full cycle 1300ms; `SPLASH_MIN_MS`/`SPLASH_MAX_MS`/
  `SPLASH_RIPPLE_TOTAL_MS` move with it on this board (1750 / 2500 / 1300ms
  vs. the landscape 1600 / 2400 / 1150ms) and
  `firmware_core::ui::splash`'s envelope test pins both pairs. Measured on the
  render: wordmark 119px wide and centred, version 41px wide and centred (that
  is the release version line, `v0.12.0` — the same string the boot path
  stamps; the 16-character width-stress fixture `ui_sim/tests/portrait_splash.rs`
  pins stays inside the frame-edge bound), and an 11px clearance between the
  version's last painted row (243) and the horizon's first (254).
- **Unprovisioned** — the same facts (wordmark + glow border, the "ask an
  admin" instruction, "Device key:" and the full 64-hex public key), with the
  landscape 320px header strip and corner-planet offsets replaced by the
  shared full-window backdrop and a `RingedPlanetCorner` at a frame-relative
  inset. The device key graduates from 8px (`size-badge`) to 10px
  (`size-meta`) because portrait has the height and the key is the one thing
  the admin transcribes; it wraps to two lines inside the 12px insets with no
  character dropped (pinned by a test that re-renders a key differing only in
  its last hex digit).

`firmware/src/ui/screens/mod.rs` compiles exactly one of each pair, selected by
the `board-heltec-v4` feature (ADR-0016 D6's compile-time-selection pattern),
so the T-Deck binary never contains a portrait arrangement and the Heltec
binary never contains a landscape one.

## Art strategy for the two art-coupled screens

ADR-0018's open question 2 ("whether the splash uses portrait art or a
deliberate crop") is settled as a mix, on the generator's evidence:

- **The full-window backdrop is reused, not regenerated.** It is uniform
  procedural star noise — no structured geometry to distort — and every
  portrait screen above already draws that same 320x240 texture at 240x320
  through `SpaceBackdrop`'s `width: parent.width; height: parent.height;`.
  A native 240x320 field would cost ~300 KB of embedded texture
  (`RgbaPremultiplied` over a full-frame bounding box) and make the splash's
  star scale the odd one out.
- **The splash's horizon is a new native 240x72 asset.**
  `firmware/assets/space/planet_horizon_portrait.png` is generated by
  `generate_assets.py::gen_planet_horizon_portrait` — a sibling generator
  function, because that script is not size-parameterised (its ring geometry
  is absolute 320px literals). It holds the landscape asset's vertical
  profile (crest rows 6 / 20 of the band, tapering to ~19 / ~70 at the side
  edges) and fits the horizontal radii to 240px. Cropping the 320px arc
  would have pushed its crest 40px off-centre; stretching it would have
  changed the limb's curvature. Embedded cost: 63,360 B, replacing the
  landscape horizon's 84,480 B in a Heltec build.
- **The unprovisioned screen needs no new art at all**: shared backdrop +
  the existing 40x40 `RingedPlanetCorner` + the existing 64x64 `CadetIdle`.
  Its landscape 320x40 header strip (48,204 B embedded) is not compiled into
  a Heltec build, so the net embedded-art change on this board is roughly
  **-69 KB**, not growth. Regenerating the asset set reproduces every
  existing PNG byte for byte (the script has fixed LCG seeds and fixed zlib
  settings) and is verified by running it twice.

## What is and is not gated

- **T-Deck pixel identity:** `cargo test -p ui_sim --test golden_framebuffers`
  runs against the committed landscape baselines in
  `ui_sim/tests/golden/framebuffers.golden`, which this work does **not**
  touch. Every landscape screen module is byte-identical to before; only
  `screens/mod.rs` gained `#[cfg]` selection.
- **Markup drift:** `cargo run -p xtask --bin xtask -- verify-screen-markup-drift`
  binds each portrait screen file to its portrait rig, so a rig cannot rot away
  from the firmware screen it mirrors. (The portrait unprovisioned screen is
  the only full-markup rig that screen has: the landscape module has none,
  and this file's single `slint!{}` block — with the diagnostics row gated by
  a `visible` property — is what makes it bindable, since the guard maps one
  block per screen/rig pair.)
- **Not yet gated (ADR-0018 D8, deliberately its own change):** portrait
  golden baselines. Each portrait screen has a host test asserting the 240x320
  frame and a non-collapsed composition, but there is no committed per-pixel
  portrait baseline. Until D8 lands, a portrait arrangement change moves these
  PNGs without failing a test — review the diff.
- **Not settable on a host:** whether the arrangements feel right under a
  thumb, and whether the panel's MADCTL switch and touch transform behave on
  the device. Those are hardware predicates.
