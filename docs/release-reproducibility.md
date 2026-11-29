# Reproducing and verifying a MeshCadet firmware release

This is the recipe for (a) rebuilding a published `vX.Y.Z` release's merged
firmware image and comparing it byte-for-byte with the published artifact, and
(b) verifying its SLSA build provenance attestation. It describes exactly what
`.github/workflows/release.yml` does — if the two ever disagree, the workflow
is buggy, not this doc. See `docs/adr/0004-release-architecture.md` §7/§8 for
the design rationale.

A rebuild can only reproduce a release byte-for-byte while the exact Ubuntu
package versions that release's Dockerfile pins are still available from the
archive it names; see "Archive churn and old releases" below.

## Why this is designed to be reproducible

A firmware image is a lot of bytes with a lot of opportunities for a rebuild
to differ from the original — compile timestamps, absolute build paths baked
into debug info or panic strings, and (specific to this project) a
build-time-generated bitmap font. Five levers close each hole:

1. **`MESHCADET_RELEASE_VERSION`** (`firmware/build.rs::emit_build_version`,
   the phase-2 seam) — the release build stamps the exact tag string into the
   boot-version string instead of deriving it from `git describe`/`git
   rev-parse`, so the binary carries no build-machine-dependent git state.
2. **`SOURCE_DATE_EPOCH`** — set to the *tag commit's own* commit date (not
   "now"), the conventional env var several toolchain components honor in
   place of a live timestamp.
3. **`RUSTFLAGS=--remap-path-prefix=...`** — rustc embeds the absolute source
   path of every compiled file (`file!()`, debug info). Every build — CI and
   your own local reproduction — mounts the checkout at the same
   container-internal path (`/build`) and uses the same fixed `CARGO_HOME`
   (`/opt/cargo`, baked into the image), so the embedded paths come out
   identical regardless of where your own checkout or cargo registry
   actually live on disk.
4. **`CONFIG_APP_REPRODUCIBLE_BUILD=y`** (`firmware/sdkconfig.defaults`) —
   esp-idf's own equivalent of (2)+(3): strips the `esp_app_desc` compile
   date/time stamp and hides absolute paths in the C components' debug
   macros. Applies to every build config, not just release.
5. **The pinned release container** (`firmware/release-container/`) — the one
   hazard (1)-(4) cannot reach: `firmware/build.rs`'s `build_emoji_font()`
   shells out to the *host's own* `gcc` + FreeType against the *host's own*
   `/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf` to rasterize the bundled
   emoji/UI font at compile time. FreeType's hinting/rasterization output can
   change across FreeType or DejaVu Sans versions even with (1)-(4) all held
   constant, so the container pins `libfreetype6-dev` and `fonts-dejavu-core`
   to exact package versions (see the Dockerfile's header comment for the
   exact versions and where they were resolved from). Those pins make a build
   fail loudly if a version disappears, but they cannot make an old tag
   rebuildable once Ubuntu has removed that version from the live archive —
   see "Archive churn and old releases" below.

The ESP-IDF version (`v5.2.2`) and the `esp` Rust toolchain fork version are
*already* pinned independent of any of this — see
`firmware/.cargo/config.toml`'s `ESP_IDF_VERSION` and the Dockerfile's
`ESP_TOOLCHAIN_VERSION` build-arg.

## Archive churn and old releases

The container's apt pins are exact, but they resolve against Ubuntu's *live*
archive, which is mutable. When Ubuntu publishes a security or stable update,
it removes the superseded `.deb` from the release/updates/security pockets and
only the new version remains. `apt-get install pkg=version` then fails loudly
(`Version '...' for 'pkg' was not found`) instead of silently substituting a
different version — the correct failure mode for a reproducibility-sensitive
build, but it means **a previous release tag stops being byte-rebuildable from
the live archive as soon as any package it pins is superseded**. The published
artifact and its provenance attestation remain verifiable; only the independent
rebuild-and-compare step is affected.

This is not hypothetical: the v0.9.0 release container originally pinned
`libfreetype6-dev=2.11.1+dfsg-1ubuntu0.3`, which Ubuntu superseded with
`2.11.1+dfsg-1ubuntu0.4` (published 2026-10-06) and removed from the live
pockets. v0.9.0 updates the pin to `0.4`; tags still pinning `0.3` need a
snapshot to rebuild.

[snapshot.ubuntu.com](https://snapshot.ubuntu.com/) keeps timestamped archive
states. To rebuild an old tag, temporarily point its apt sources at a snapshot
timestamp where the tag's exact versions exist. For example, this substitution
points the `0.4`-pinned v0.9.0 container at the 2026-11-15 snapshot:

```sh
# Insert after the FROM line and before the apt-get update RUN step.
ARG UBUNTU_SNAPSHOT=20261115T000000Z
RUN sed -i \
      -e "s|http://archive.ubuntu.com/ubuntu|https://snapshot.ubuntu.com/ubuntu/${UBUNTU_SNAPSHOT}|g" \
      -e "s|http://security.ubuntu.com/ubuntu|https://snapshot.ubuntu.com/ubuntu/${UBUNTU_SNAPSHOT}|g" \
      /etc/apt/sources.list
```

For a tag pinning `0.3`, use a timestamp before the supersession (for example
`20261001T000000Z`, verified to carry `0.3`). Snapshot timestamps are
permanent, so this is a durable recovery path. It is deliberately a manual
recovery step rather than the committed default: switching the release
container's apt sources to `snapshot.ubuntu.com` changes the image's package
provenance and needs its own verified image build (including confirming the
base image's apt source layout) before it can replace the live archive.

## Rebuilding a release

```sh
git clone https://github.com/jagoda/meshcadet.git
cd meshcadet
git checkout vX.Y.Z          # the tag you want to reproduce

# The tag's commit date, in Unix epoch seconds — same value release.yml uses.
SOURCE_DATE_EPOCH=$(git log -1 --format=%ct HEAD)

docker build -f firmware/release-container/Dockerfile -t meshcadet-release-builder firmware

mkdir -p dist
for board in tdeck-plus heltec-v4; do
  docker run --rm -v "$PWD:/build" meshcadet-release-builder \
    "vX.Y.Z" "$SOURCE_DATE_EPOCH" "$board"
done

# build.sh writes one update-meta-<board>.json fragment per board; the release
# workflow folds them into the published update-meta.json exactly this way.
firmware/release-container/generate-update-meta.sh --merge dist dist/update-meta.json

sha256sum \
  "dist/meshcadet-vX.Y.Z-tdeck-plus-merged.bin" \
  "dist/meshcadet-vX.Y.Z-tdeck-plus-app.bin" \
  "dist/meshcadet-vX.Y.Z-heltec-v4-merged.bin" \
  "dist/meshcadet-vX.Y.Z-heltec-v4-app.bin"
```

Compare that `sha256sum` output against the `SHA256SUMS` file attached to the
`vX.Y.Z` GitHub Release. They must match exactly. The same `docker run`s also
write `dist/update-meta-<board>.json` fragments (shared `layout_hash`/
`upgrade_safe`, per-board `app_asset` — see
`docs/adr/0008-nondestructive-update-artifacts.md`), which the merge command
above turns into the published `update-meta.json`. `manifest.json` and
`manifest-update.json` are generated separately, by `release.yml` itself,
not by this container (they're pure text, no build output needed) — so
there's nothing to reproduce-and-compare for those two, only to diff against
the published copy.

Tags released before `build.sh` became board-aware used its old two-argument
invocation and the unsuffixed `meshcadet-vX.Y.Z-{merged,app}.bin` names; when
rebuilding one of those, check out the tag first (its own script has that
usage) and compare against that release's `SHA256SUMS`. Already-published
assets are immutable, and the site flasher still accepts the T-Deck's
historical unsuffixed names.

**If `docker build` fails to install a pinned `libfreetype6-dev`/
`fonts-dejavu-core` version** with `Version ... was not found`, Ubuntu has
superseded that version in the live archive. Use the snapshot procedure in
"Archive churn and old releases" above; do not relax the pin to a floating
version.

## Verifying the provenance attestation

Every release is attested via `actions/attest-build-provenance` over every
published asset: one `meshcadet-vX.Y.Z-<board>-merged.bin` and
`meshcadet-vX.Y.Z-<board>-app.bin` per board (`tdeck-plus`, `heltec-v4`),
`manifest.json`, `manifest-update.json`, `update-meta.json`, `SHA256SUMS` —
see `docs/adr/0008-nondestructive-update-artifacts.md` for the three assets
added alongside the original merged-image/`manifest.json`/`SHA256SUMS` set
ADR-0004 §7/§8 established — plus `NOTICE`, `NotoEmoji-LICENSE.txt`,
`NotoColorEmoji-LICENSE.txt` (added by `meshcadet-emoji-picker-color-cells`),
and `DejaVuSans-LICENSE.txt`, attached so the SIL OFL 1.1 condition-2
obligation that already applied to the git tree also travels with the
redistributed binaries — see `docs/licensing/DEPENDENCY-AUDIT.md` "Bundled
font assets"). Pre-per-board releases (and therefore their attestations) keep
their historical unsuffixed T-Deck names.
Verify a downloaded asset against GitHub's
attestation transparency log with the `gh` CLI:

```sh
gh attestation verify meshcadet-vX.Y.Z-tdeck-plus-merged.bin --repo jagoda/meshcadet
gh attestation verify meshcadet-vX.Y.Z-heltec-v4-merged.bin --repo jagoda/meshcadet
```

A passing verification proves the file was built by the
`.github/workflows/release.yml` workflow, from the `jagoda/meshcadet`
repository, at the commit tagged `vX.Y.Z` — it does not, by itself, prove
byte-reproducibility (that's what the rebuild-and-`sha256sum`-compare
recipe above is for). Run both checks for full confidence: attestation
proves *provenance* (who built it, from what source); the rebuild proves
*reproducibility* (that anyone else, not just GitHub's runners, gets the
same bytes from that source).

## What's flashed where

The merged image is a single flat binary meant to be written starting at
flash offset `0x0`. It concatenates, at the fixed offsets
`firmware/partitions.csv` and `firmware/scripts/flash-with-partition-table.sh`
already document for this hardware:

| Offset   | Content                                              |
|----------|-------------------------------------------------------|
| `0x0`    | bootloader (ESP32-S3's bootloader offset — not `0x1000`, that's original ESP32) |
| `0x8000` | the custom `partition-table.bin` (carries the `mc_hist` history partition) |
| `0x10000`| the app image (`factory` partition)                  |

A bare app `.bin` flashed alone onto a device that does **not already**
carry this project's custom partition table (a fresh/unprovisioned device,
or one whose installed layout doesn't match) will not boot correctly — see
`firmware/scripts/flash-with-partition-table.sh`'s header comment for the
full story on why this project's partition table can't just be passed to
`espflash --partition-table` directly. As of
`docs/adr/0008-nondestructive-update-artifacts.md`, each board's app image
(`meshcadet-vX.Y.Z-<board>-app.bin`) is ALSO published standalone,
specifically to be flashed alone at `0x10000` over a device that already runs
a layout-compatible MeshCadet build (i.e. an in-place, non-destructive
upgrade) — that ADR is the compatibility-gate design (`layout_hash`/
`upgrade_safe`, shared by both boards because the partition layout is) plus
the per-board `builds[]` extension to `update-meta.json` governing when doing
so is safe.
