# SPDX-License-Identifier: GPL-3.0-only
#
# Pinned build container for MeshCadet's tag-fired production firmware release
# (.github/workflows/release.yml). See docs/release-reproducibility.md for the
# full rebuild + verify recipe this image is one half of.
#
# WHY A CONTAINER, NOT JUST ENV VARS (do not simplify this away):
#
# firmware/build.rs's build_emoji_font() shells out to the HOST'S OWN `gcc` +
# `libfreetype2` (via pkg-config) against the HOST'S OWN
# /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf to rasterize the bundled
# emoji/UI font at compile time (see that file's own header comment). FreeType's
# hinting/rasterization output — and therefore the exact glyph bitmap bytes
# baked into the firmware image — can change across FreeType or DejaVu Sans
# versions, even with byte-identical source, `SOURCE_DATE_EPOCH`, and
# `--remap-path-prefix` all held constant. Pinning `libfreetype6-dev` and
# `fonts-dejavu-core` to exact package versions closes that hole. Everything
# else this Dockerfile installs (ESP-IDF, the `esp` Rust toolchain fork) is
# ALREADY pinned by version, independent of the container — see
# `firmware/.cargo/config.toml`'s `ESP_IDF_VERSION` and the
# `ESP_TOOLCHAIN_VERSION` build-arg below — so the container's job is
# specifically to also pin the two packages that gate byte-reproducibility,
# not to re-pin things already pinned elsewhere.
#
# BASE IMAGE: pinned by digest (not just tag) so the underlying rootfs never
# drifts under this Dockerfile. Digest resolved from `docker pull ubuntu:22.04`
# on 2026-07-11 — see docs/release-reproducibility.md for the refresh
# procedure if this ever needs to move (e.g. Ubuntu 22.04's live archive prunes
# the pinned freetype/dejavu package versions below, which makes old tags stop
# rebuilding; that doc's "Archive churn and old releases" section covers the
# snapshot.ubuntu.com recovery path).
FROM ubuntu:22.04@sha256:0e0a0fc6d18feda9db1590da249ac93e8d5abfea8f4c3c0c849ce512b5ef8982

# Fail the build immediately if any command in a pipeline fails (not just the
# last one) — e.g. the `curl | sh` rustup install below silently "succeeds"
# with an empty rustup-init script if the curl half fails, without this.
SHELL ["/bin/bash", "-o", "pipefail", "-c"]

# Pinned exact package versions for the byte-reproducibility-critical pair
# (see header comment). Versions current in the Ubuntu 22.04 (jammy) archive
# as of 2026-11-15 — verified against the jammy, jammy-updates and
# jammy-security Packages indexes and their .deb URLs.
#
# FREETYPE_DEV_VERSION bumped 2.11.1+dfsg-1ubuntu0.3 -> ...0.4 on 2026-11-15:
# Ubuntu published 0.4 to jammy-security/jammy-updates on 2026-10-06 and
# removed 0.3 from all three live pockets, so the old pin no longer resolved
# and would have failed the v0.9.0 release build. DEJAVU_CORE_VERSION is
# unchanged and still current in the jammy release pocket.
#
# These pins are exact but the live archive is mutable: `apt-get install
# pkg=version` fails loudly (not silently upgrades) once Ubuntu supersedes a
# version, which is the correct failure mode for a reproducibility-critical
# pin — but it also means an old tag is not rebuildable from the live archive
# after that happens. See docs/release-reproducibility.md's "Archive churn and
# old releases" section for the snapshot.ubuntu.com recovery procedure.
ARG FREETYPE_DEV_VERSION=2.11.1+dfsg-1ubuntu0.4
ARG DEJAVU_CORE_VERSION=2.37-2build1

# `esp` Rust toolchain fork version (espup --toolchain-version). Independent
# pin from ESP_IDF_VERSION (firmware/.cargo/config.toml) — the Xtensa rustc
# fork and the ESP-IDF C SDK version separately. Bump deliberately, in its own
# PR, if this ever needs to move.
#
# Bumped 1.86.0.0 -> 1.90.0.0 (rustc 1.86.0-nightly -> 1.90.0-nightly) 2026-07-12:
# the v0.1.0 release build failed cargo resolution because the workspace's
# locked dependency tree had drifted past what 1.86.0.0 (rustc 1.86) can
# compile — typed-index-collections 3.5.0 (rust-version 1.90.0), smol_str
# 0.3.6 (rust-version 1.89), slint 1.16.1 (rust-version 1.88) all need newer
# rustc than the pin provided. Chose to move THIS pin forward rather than
# pin those crates back down in Cargo.lock: slint in particular would have
# needed a 3-minor-version downgrade (1.16.1 -> 1.13.x) to clear rustc 1.86,
# which risks losing UI-toolkit fixes/features already relied on elsewhere in
# firmware/src/ui and is a far larger, riskier diff than one version-arg
# bump. 1.90.0.0 is the oldest esp-rs/rust-build release that satisfies all
# three crates' rust-version floors (exactly meets typed-index-collections'
# 1.90.0), keeping the toolchain jump minimal. Reproducible-build stability
# is unaffected: this ARG is still a single exact pinned version, just a
# newer one — reproducibility requires an exact pin, not a specific old one.
ARG ESP_TOOLCHAIN_VERSION=1.90.0.0

ENV DEBIAN_FRONTEND=noninteractive \
    CARGO_HOME=/opt/cargo \
    RUSTUP_HOME=/opt/rustup \
    PATH=/opt/cargo/bin:/root/.cargo/bin:$PATH

# ── ESP-IDF v5.2.2 native build prerequisites ────────────────────────────────
# Per Espressif's documented Linux prerequisite list for this ESP-IDF release
# (git/wget/flex/bison/gperf/python3/cmake/ninja-build/ccache/libffi-dev/
# libssl-dev/dfu-util/libusb-1.0-0), plus build-essential/pkg-config/curl/
# unzip/ca-certificates for espup + our own build.rs steps, plus the two
# byte-reproducibility-pinned packages from the header comment.
#
# Only libfreetype6-dev/fonts-dejavu-core need an exact-version pin (see
# header comment: they're the one lever that reaches build.rs's
# byte-reproducibility-critical emoji-font generation). Pinning every
# transitive apt package here would be brittle (archive-prune risk
# multiplied across a dozen packages) for no reproducibility benefit, since
# none of the others' versions can change the firmware image's bytes: the
# actual cross-compiler is the separately-pinned `esp` toolchain fork +
# ESP_IDF_VERSION, not this container's host gcc/cmake/ninja.
#
# `fontconfig` (added 2026-07-12, found missing while verifying the
# ESP_TOOLCHAIN_VERSION bump above): firmware/.cargo/config.toml sets
# SLINT_EMBED_TEXTURES=1, which makes i-slint-compiler resolve the generic
# "sans-serif" family to an actual font file via the host's fontconfig at
# proc-macro expansion time, then pre-rasterize glyph bitmaps from it — a
# SECOND host-font-dependent codegen path, distinct from build.rs's own
# build_emoji_font() FreeType/DejaVu shell-out described in the header
# comment. Without libfontconfig1 + the fontconfig-config generic-alias
# database, i-slint-compiler fails outright ("internal error: could not
# determine a default font for sans-serif") — it can't even discover DejaVu
# Sans, let alone rasterize it. No exact-version pin needed here (unlike
# freetype/dejavu): with fonts-dejavu-core the only font package installed,
# fontconfig has exactly one candidate to resolve "sans-serif" to regardless
# of its own version, and the actual glyph rasterization is done by
# i-slint-compiler's own vendored Rust rasterizer (pinned via Cargo.lock,
# not this container) — fontconfig here is purely font *discovery*, not
# rendering, so it doesn't reach the byte-reproducibility surface the
# header comment is about.
# Apt fetch retries: the Ubuntu archive is an external prerequisite, so a
# transient mirror/egress hiccup must not fail an otherwise-correct image.
# Retry each failed fetch/install up to 3 times with a 30 s network timeout.
# This changes retry behaviour only: the base image, package set, and exact
# freetype/dejavu pins below are unchanged.
# hadolint ignore=DL3008
RUN apt-get -o Acquire::Retries=3 \
      -o Acquire::http::Timeout=30 \
      -o Acquire::https::Timeout=30 \
      update && \
    apt-get -o Acquire::Retries=3 \
      -o Acquire::http::Timeout=30 \
      -o Acquire::https::Timeout=30 \
      install -y --no-install-recommends \
      build-essential pkg-config curl unzip ca-certificates git \
      wget flex bison gperf python3 python3-pip python3-venv \
      cmake ninja-build ccache libffi-dev libssl-dev dfu-util libusb-1.0-0 \
      fontconfig \
      "libfreetype6-dev=${FREETYPE_DEV_VERSION}" \
      "fonts-dejavu-core=${DEJAVU_CORE_VERSION}" \
    && apt-mark hold libfreetype6-dev fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*

# ── Rust: rustup + the `esp` Xtensa toolchain fork (espup) + ldproxy ────────
# Mirrors ci.yml's `firmware` job (same esp-rs/xtensa-toolchain action, same
# ldproxy install) so this container's toolchain provenance matches CI's,
# just pinned to an exact version here instead of "latest".
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | \
      sh -s -- --profile minimal --default-toolchain stable -y && \
    curl -LO "https://github.com/esp-rs/espup/releases/latest/download/espup-x86_64-unknown-linux-gnu.zip" && \
    unzip -o espup-x86_64-unknown-linux-gnu.zip -d /opt/cargo/bin && \
    chmod +x /opt/cargo/bin/espup && \
    rm espup-x86_64-unknown-linux-gnu.zip && \
    espup install -l debug --targets esp32s3 --toolchain-version "${ESP_TOOLCHAIN_VERSION}" --export-file /opt/export-esp.sh && \
    cargo install ldproxy --locked

# `espup install` writes rustup's `esp` toolchain plus a shell snippet
# (/opt/export-esp.sh) exporting LIBCLANG_PATH/CLANG_PATH/PATH for it. That
# snippet must be sourced in every RUN/entrypoint step that builds the
# firmware crate (firmware/rust-toolchain.toml pins channel "esp", which only
# exists once this snippet's PATH additions make `rustup`'s `esp` toolchain
# reachable) — release-container/build.sh (the container's ENTRYPOINT) does
# this first.
# generate-update-meta.sh: the layout-compatibility-gate step build.sh
# shells out to (docs/adr/0008-nondestructive-update-artifacts.md D2) — split
# out so it has its own test coverage
# (release-container/generate-update-meta.test.sh) independent of a full
# image build; see that script's own header comment.
COPY release-container/build.sh /opt/build.sh
COPY release-container/generate-update-meta.sh /opt/generate-update-meta.sh
RUN chmod +x /opt/build.sh /opt/generate-update-meta.sh

WORKDIR /build
ENTRYPOINT ["/opt/build.sh"]
