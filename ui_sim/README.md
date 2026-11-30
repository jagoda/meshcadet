# `ui_sim` — host-sim render rig for the space-theme image-asset pipeline

Built for the space-theme UI's walking-skeleton milestone M1.

## Why this crate exists

`firmware/` is a DETACHED Cargo workspace: it cross-compiles for
`xtensa-esp32s3-espidf` under the `esp` toolchain and links `esp-idf-svc`/
`esp-idf-hal`, neither of which builds for the host (see
`firmware/Cargo.toml`'s own doc comment). That means there is no way to run
the actual firmware UI on this machine, or in CI, to *see* whether a given
`slint::slint!{}` markup change renders correctly — short of flashing real
hardware, which the project's development process explicitly reserves for a
single hardware-acceptance test at the end of the theme rollout.

This crate closes that gap for the one previously-unproven mechanism that
needed de-risking before committing to it across 7 more screens:
**Slint `Image` assets through the inline `slint!{}` macro**, both ways
described in the design's asset-architecture options table:

1. **PRIMARY** — `@image-url("...")` + `SLINT_EMBED_RESOURCES=embed-for-
   software-renderer`, which decodes a real PNG at HOST compile time (via
   the `image` crate, already pulled in transitively by
   `i-slint-compiler`'s `software-renderer`/`image` features — no new Cargo
   dependency was needed to unlock this) into raw pixel data baked into the
   component's init code. This is the path `firmware/src/ui/screens/
   unprovisioned.rs` ships in production (`firmware/.cargo/config.toml` sets
   the identical env var for the esp target build).
2. **FALLBACK** — `build.rs` computes a packed-RGB565 `u16` array directly
   (same "generate a byte array" shape as `firmware/gen_emoji_font.c`'s font
   pipeline, minus the external FreeType tool since there's no text to
   rasterise), unpacked at runtime into a `SharedPixelBuffer<Rgb8Pixel>` fed
   to `slint::Image::from_rgb8`. Not shipped in `unprovisioned.rs` — the
   primary path built and rendered correctly, so there was no need to ship a
   second production image-loading mechanism — but proven end-to-end here as
   the documented, exercised fallback the design called for.

Both mechanisms render into ONE frame (`ui_sim::render_host_sim_frame`),
importing the REAL `firmware/src/ui/theme.slint` by relative path (not a
fork) and referencing the REAL `firmware/assets/space/*.png` files
`unprovisioned.rs` also uses, so this is genuinely proving the mechanism the
production screen depends on — not a look-alike.

## What shipped vs. what's exercised

**Shipped** (in `firmware/src/ui/screens/unprovisioned.rs`, the pilot
screen): the PRIMARY `@image-url` +
`SLINT_EMBED_RESOURCES=embed-for-software-renderer` path, for all three
assets (starfield header, corner planet, Cadet mascot hero). Confirmed to
build AND render correctly both here (host-sim) and on the real
`xtensa-esp32s3-espidf` cross-compile target (`cargo build --release`
in `firmware/`; the measured flash delta is documented in ADR-0003).

**Exercised, not shipped**: the FALLBACK build.rs-byte-array +
`SharedPixelBuffer` path, proven by this crate's "moon" swatch. Kept
in reserve per the design ("if the primary path fails both ways, abort") —
it did not fail, so there was no reason to carry a second, unused runtime
image-loading code path into the shipped screen.

## Reproducing the evidence

```sh
cargo test -p ui_sim   # asserts non-blank pixels for all three regions
cargo run  -p ui_sim   # regenerates docs/renders/unprovisioned-space-host-sim.png
```

The PNG this produces is checked into the repo at
`docs/renders/unprovisioned-space-host-sim.png` — the human-visible
host-sim render deliverable this crate exists to produce. It shows (left to
right, top to bottom): the sparse gold/white starfield header strip and
ringed corner planet (both PRIMARY path), and the moon-silver swatch
standing in for the mascot position (FALLBACK path) — deliberately NOT a
pixel-for-pixel mirror of `unprovisioned.rs`'s full markup (no wordmark
text, no animations — those are plain Slint features every other themed
screen already proves), isolating exactly the one mechanism this crate
exists to de-risk.

## Motif-library render rig (M2)

`ui_sim::motif_library` is a SECOND, independent render path added by M2 —
it proves the shared `firmware/src/ui/motifs.slint` asset+motion-helper
library (the full celestial set: starfield, ringed planet, crescent moon,
comet, rocket; the remaining Cadet mascot poses: wave, thumbs-up, sleeping,
peeking; and the four one-shot motion helpers named in the design:
`MascotBob`, `Twinkle`, `RocketOnSend`, `CometOnNotify`), as opposed to the
`HostSimUi`/`render_host_sim_frame` pair above, which remains M1's untouched
walking-skeleton proof (already independently re-verified against a specific
landed commit).

It is a separate component, a separate `Platform` installer
(`MotifLibraryFrame`), and a separate Cargo integration-test file
(`tests/motif_library.rs`, not a `#[cfg(test)]` module in `lib.rs`) —
Slint enforces one `Platform` singleton per process, and `tests/*.rs` files
each get their own process, which is what keeps the two render rigs from
colliding when `cargo test -p ui_sim` runs both.

```sh
cargo test -p ui_sim --test motif_library        # asserts every asset/motion-helper
cargo run  -p ui_sim --bin motif_library_render  # regenerates docs/renders/motif-library-host-sim.png
```

The one-shot motion helpers are exercised for BOTH their rest and settled/
fired states (`RocketOnSend`/`CometOnNotify` are also captured mid-flight,
since a comet that sweeps and fades has no single frame between "off left"
and "off right, invisible" that alone proves motion occurred — see the
test's own comments for the exact timing rationale). `firmware/src/ui/
screens/unprovisioned.rs` (M1's pilot) does NOT import `motifs.slint` — the
design excludes it from the 7-screen fan-out, so it is left exactly
as originally verified.

## Landing-page promo screenshots

Four render rigs (`contact_list_promo`, `message_view_promo`,
`compose_promo`, `splash_promo`) produce the promotional screenshots on
`site/index.html`'s `#screenshots` gallery — one of them (`contact_list_promo`)
twice over, via two separate binaries, since the same contact-list screen's
markup renders both the Contacts tab and the Groups tab. Unlike every rig
above — each a narrow, single-mechanism proof — these copy their target
production screen's full `slint::slint!{}` markup (`firmware/src/ui/screens/
{contact_list,message_view,compose,splash}.rs`) VERBATIM, because the
deliverable is a screenshot of the REAL screen, seeded with tasteful,
OSS-appropriate sample data (space-mission callsigns, no PII, no internal
vernacular), not a narrow proof. Same real `theme.slint`/`motifs.slint`
relative-path imports as every rig above.

One deliberate refinement of "verbatim": the rigs do not re-declare any
markup that has been extracted into the shared component layer. They `import`,
from the same `firmware/src/ui/*.slint` files the real screens import:
`contact_row.slint` / `message_bubble.slint` (rows and bubbles),
`status_bar.slint` (the header band and its signal/battery cluster — the
`contact_list_promo` tab bar keeps its own band and composes only
`StatusIndicators`), and `keypad.slint` (the lock screen's numeric pad) and `pin_dots.slint` (its
four-dot PIN progress row). That
is strictly stronger than a copy: the rig and the firmware screen cannot
disagree about that structure, and `xtask`'s `verify-screen-markup-drift`
guard keeps comparing everything the screen still declares inline (tab bar,
header, list, bottom bar, settings rows) under its documented firmware→rig
import-path rewrite.

```sh
cargo run -p ui_sim --bin contact_list_promo_render  # site/assets/screenshot-contacts.png
cargo run -p ui_sim --bin groups_promo_render         # site/assets/screenshot-groups.png
cargo run -p ui_sim --bin message_view_promo_render  # site/assets/screenshot-messages.png
cargo run -p ui_sim --bin compose_promo_render       # site/assets/screenshot-compose.png
cargo run -p ui_sim --bin splash_promo_render         # site/assets/screenshot-splash.png
```

`groups_promo_render` seeds a MIXED Groups list (a true channel and a
room-server entry) and switches the shared UI to that tab, so the room
entry's `is_room` avatar-color distinction (a channel's `Theme.select` vs. a
room's `Theme.nebula-violet` — see `ui_sim/tests/room_list_entry.rs`) shows
up on the landing page, not just in a test assertion.

Regenerate all five after any change to one of the underlying screens'
markup, `theme.slint`, or `motifs.slint` by re-copying the updated markup
into the corresponding `ui_sim::*_promo` module and re-running its
binary(-ies) — see `site/README.md`'s `assets/` bullet for the site-side
half of this contract.

**All twelve checked-in PNGs are byte-reproducible.** `site/assets/
screenshot-*.png` come from the five promo binaries above, and
`docs/renders/*-host-sim.png` from `space_backdrop_render`,
`splash_lineart_render`, `motif_library_render`, `compose_send_render`,
`gps_status_rows_render`, `list_pane_backdrop_render`, and the `ui_sim`
binary (the `HostSimUi` host-sim frame). Two consecutive runs of each
produce identical bytes on a given host, so a diff after a rig run is
always a real render change, never encoder noise or float jitter —
verified for all twelve on 2026-11-28 (two consecutive runs, identical
SHA-256 per file; see the commit that refreshed them).
The Heltec gallery's `site/assets/heltec-*.png` are copies of
`docs/renders/portrait-screens/*.png` and `docs/renders/
compose-heltec-osk.png`, regenerated by `portrait_capture` /
`compose_heltec_osk` (see those files' own docs).

**Font provisioning is a silent regeneration hazard, distinct from markup
drift — now closed by automated registration + a build-time lint, not human
pre-flight review.** `SLINT_EMBED_TEXTURES=1` (root `.cargo/config.toml`)
bakes glyph bitmaps at **compile time**, from whatever the build host's
`fontconfig` resolves "sans-serif" to — NOT from the real on-device
`MeshCadetEmoji` bitmap font. A host whose font stack is DejaVu-only (no
emoji-covering fallback) doesn't render a visible tofu box for a Unicode
emoji glyph these markups reference (📻, 😀, 📤, 🔒, …) — it renders
**nothing**, a blank gap indistinguishable from a correct render on casual
inspection. Confirmed 2026-08-23
(`meshcadet-site-screenshot-refresh-20260822-174709190`): a container with
only `fonts-dejavu-core` installed silently dropped splash's 📻 glyph and
compose's 📤 Send-button glyph entirely from the regenerated PNGs.

Fix (2026-08-29): `build.rs::build_emoji_font` now runs the SAME
`firmware/gen_emoji_font.c` generator against the SAME
`firmware/assets/NotoEmoji-Regular.ttf` firmware's own build does, producing
the IDENTICAL on-device `MeshCadetEmoji` bitmap font this crate's own
`register_device_font` (`src/lib.rs`) registers on every promo/host-sim
render rig — mirroring `firmware/src/ui/platform.rs::TDeckPlatform::
install`'s "registered first, before any component init" ordering, so it
structurally shadows whatever the `SLINT_EMBED_TEXTURES` compile-time bake
did or didn't manage to embed, regardless of the build host's fontconfig.
`build.rs::lint_font_provisioning` enforces this at BUILD time (`cargo
build`/`run`/`test`, not just a pre-flight checklist step a human can skip):
it fails the build with a named, actionable error if any gated render rig
(the five promo screenshots, `HostSimUi`, `compose_send`,
`gps_status_rows`, `list_pane_backdrop`, `motif_library`/`space_backdrop`,
`lock_screen`, or `splash_lineart`) stops calling
`ui_sim::register_device_font` before showing its UI, or moves the call
after `.show()`, or adds a second window without registering for it. See
`build.rs::lint_font_provisioning`'s doc comment for the full incident
writeup and the mechanism this enforces.

Still required on the build machine (`build_emoji_font`'s own
prerequisites, same as `firmware/build.rs`'s): `gcc`, `pkg-config`,
`libfreetype6-dev`, and DejaVu Sans at
`/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf` (`fonts-dejavu-core`) —
already installed by CI's "Install native build prerequisites" step for
every `ui_sim`/`firmware` job.

## Golden-framebuffer regression gate

There is no golden *PNG* comparison anywhere in this repo — PNG bytes depend
on the encoder, and a single changed pixel is hard to spot in an image diff.
Instead, `tests/golden_framebuffers.rs` renders all twelve `cargo run --bin`
rigs (each in its own process; Slint allows one `Platform` per process),
hashes each framebuffer, and compares it with the committed
expectations in `tests/golden/framebuffers.golden`:

```sh
cargo test -p ui_sim --test golden_framebuffers   # the gate (part of `cargo test -p ui_sim`)
```

The hash is FNV-1a 64 over the framebuffer's pixel data (width/height plus
every RGB565 pixel as a little-endian `u16`) — the PNG encoder is not in the
path. Alongside the whole-frame hash the expectation file stores an 8x6 grid
of block hashes (40x40 px each) so a failure can report a rough magnitude and
location instead of only "hashes differ":

```text
rig `gps_status_rows`: expected hash 1234... Actual hash 5678...
  rough mismatch magnitude: 1 of 48 (40x40 px) blocks differ,
  first differing block at x=280, y=200
```

Every gated rig registers the real on-device `MeshCadetEmoji` bitmap font
(above), and the splash capture pins a fixed sentinel version string instead
of `env!("CARGO_PKG_VERSION")`, so the gate is host-independent and does not
move on a release-version bump. Verified by rebuilding with a deliberately
different compile-time default font (`SLINT_DEFAULT_FONT=DejaVuSerif.ttf`, a
different face from the usual sans-serif bake): all twelve hashes still
matched. Temporarily removing `register_device_font` from just
`gps_status_rows` under that same build changed 24 of its 48 blocks — i.e.
the bake really was different, and registration is what neutralises it.
`build.rs::lint_font_provisioning` fails the build if any gated rig drops
registration or adds a second window without it.

Regenerate the expectations ONLY for an intentional pixel change:

```sh
UPDATE_GOLDEN=1 cargo test -p ui_sim --test golden_framebuffers
# or simply: UPDATE_GOLDEN=1 cargo test -p ui_sim
```

A normal `cargo test` run never writes the file — the update path is gated on
an exact `UPDATE_GOLDEN=1`. Commit the expectation diff with the markup
change; regenerate the human-visible PNGs separately (`site/assets/*.png`,
`docs/renders/*.png`) rather than folding them into a pixel-gate change.

## Committed-asset version guard

The gate above deliberately pins a sentinel version line
(`golden::SPLASH_GOLDEN_VERSION`) so a release bump never moves a hash — which
means it cannot tell you that a checked-in splash PNG still shows an old (or
invented) version. That gap shipped twice: `site/assets/screenshot-splash.png`
sat at `v0.8.0` across four release bumps, and the Heltec portrait splash carried
a hand-written `v<semver> (<short-sha>)` — a semver the workspace was never at,
beside a commit hash that does not exist in this repository — because the
capture binary, not the rig, owned the string.

`ui_sim::asset_guard` closes it. Three integration tests, one per render rig
(Slint's one-`Platform`-per-process rule), re-render the splash at
`concat!("v", env!("CARGO_PKG_VERSION"))` and require the committed file to
show that line:

```sh
cargo test -p ui_sim --test site_asset_splash_landscape   # site/assets/screenshot-splash.png
cargo test -p ui_sim --test site_asset_splash_portrait    # docs/renders/portrait-screens/splash.png + its site copy
cargo test -p ui_sim --test site_asset_splash_lineart     # docs/renders/splash-lineart-host-sim.png
```

The comparison is scoped to the version line's rows (located by
`Theme.text-muted`, the only token the line is painted in) rather than the
whole frame, because the backdrop twinkles and `MascotBob` is wall-clock: a
frame diff would be timing-flaky, the version line is static. Each test also
renders once at a non-version sentinel string and requires the pixels inside
that band to move, so a rig that stopped painting `version_str` fails the
guard instead of silently passing it. A version bump therefore fails all
three until the three PNGs are regenerated — that is the intended signal.

## Markup drift guard

The golden gate proves the *rig's* pixels did not change; it cannot prove the
rig is still a copy of the real T-Deck screen. `xtask`'s
`verify-screen-markup-drift` guard closes that half: it extracts each
`slint!{}` block from `firmware/src/ui/screens/*.rs` and compares it with the
corresponding rig's hand-copied block, after normalising comments,
whitespace/reflow, the necessarily-different import paths, and an explicit
per-rig allow-list of documented substitutions (backdrop-image binding,
`lock_screen`'s omitted backdrop/fade, `splash_lineart`'s pinned version,
and `compose_promo`'s deliberately unported colour-emoji cell). The firmware
screen is the source of truth: when the two disagree, the rig is wrong.

```sh
cargo run -p xtask --bin xtask        # includes verify-screen-markup-drift
cargo test -p xtask screen_markup_drift
```

A new screen file that is neither bound to a rig nor explicitly allow-listed
fails the guard, so the gap cannot silently reopen. The allow-list itself is
checked: a substitution or allow-list entry that no longer applies is a hard
failure, never a silent skip.

## Env requirements

`SLINT_EMBED_TEXTURES=1` and `SLINT_EMBED_RESOURCES=embed-for-software-renderer`
must be visible as real process env vars when this crate's `slint::slint!{}`
macro expands. Cargo config resolution walks UP from the invoking CWD, so
a root `cargo test`/`cargo run -p ui_sim` (CWD = repo root) only ever reads
the ROOT `.cargo/config.toml` — that's where these two vars live (see that
file's own comment for why a nested `ui_sim/.cargo/config.toml` would
silently not apply to that invocation).
