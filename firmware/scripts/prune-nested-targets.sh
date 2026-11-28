#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
#
# Remove recursive `<...>/out/target` directory trees from a firmware target dir.
#
# WHAT GOES WRONG
# ---------------
# A build leaves trees like:
#
#   firmware/target/<triple>/<profile>/build/esp-idf-sys-<hash>/out/target/
#       <triple>/<profile>/build/esp-idf-sys-<hash>/out/target/...
#
# This is NOT a recursive cargo invocation. A traced clean build shows no
# nested cargo at all (only `cargo metadata` and `cargo locate-project`, both
# with cwd = firmware/). The trees are a path-preserving file copy done by
# esp-idf-sys's build script:
#
#   * firmware/.cargo/config.toml sets
#       ESP_IDF_GLOB_PARTITIONS_BASE = { value = ".", relative = true }
#       ESP_IDF_GLOB_PARTITIONS_CSV  = "partitions.csv"
#     so Cargo resolves the base to the firmware crate root.
#   * esp-idf-sys 0.37.2's cargo_driver calls
#     embuild::build::tracked_env_globs_iter. embuild 0.33.1's globwalk is
#     RECURSIVE, follows symlinks, and matches every `partitions.csv` anywhere
#     under firmware/ - including .embuild/ and target/.
#   * For each match it copies the file to `OUT_DIR/<path relative to
#     firmware>`. A source
#         .../esp-idf-sys-<hash>/out/partitions.csv
#     is therefore recreated at
#         OUT_DIR/target/<triple>/<profile>/build/esp-idf-sys-<hash>/out/partitions.csv
#
# The esp-idf-sys hash repeats because it is a copied path component, not a
# rerun build. The copied tree contains partitions.csv files and directory
# skeletons, not build artifacts (verify: the nested `out` has no
# build.ninja/bindings.rs/objects). Every profile/feature hash copies every
# other hash's path skeleton, so the copies multiply across rebuilds; the
# owner's tree reached ~1.3 M files and ~15 GB, and at its worst exhausted the
# filesystem's inodes. Deleting only the deepest level is not enough: the
# parent `out/target` must go, or the next build's glob copies it again.
#
# WHAT THIS SCRIPT DOES
# ---------------------
# Finds every `.../out/target` DIRECTORY under the target dir and removes the
# whole subtree, outermost first (`find -prune`), repeating until none remain.
# It is idempotent: with nothing to remove it prints "nothing to do", exits 0.
#
# SAFETY
# ------
# * The target root is resolved with `cd -P`, so a symlinked target dir is
#   handled as the real directory it points to.
# * `find -P` never follows symlinks and `-type d` only matches real
#   directories, so a symlink named `target` cannot make this walk outside the
#   target tree.
# * Every candidate must still be lexically under the resolved target root, and
#   removal uses the path `find` returned. `rm -rf` does not follow symlinks
#   *inside* the tree it deletes, so a symlink to `/` or `$HOME` is unlinked,
#   not traversed.
# * Only `out/target` directories are touched. Ordinary intermediate objects
#   and build-script `out/` contents are left alone.
#
# USAGE
#   firmware/scripts/prune-nested-targets.sh
#   CARGO_TARGET_DIR=/path/to/target firmware/scripts/prune-nested-targets.sh
#
# The Heltec build scripts call this before every build so a contaminated tree
# self-heals. It is also safe to run by hand (e.g. before `cargo clean`).
#
# PREVENTION / CARGO_TARGET_DIR
# -----------------------------
# The root-cause fix is to stop the recursive glob from scanning target/ (or
# to stop globbing entirely and copy only firmware/partitions.csv); that is a
# config/build-script change, not something this script can do safely. An
# absolute CARGO_TARGET_DIR only helps if it points OUTSIDE firmware/ - if it
# is still firmware/target, the recursive glob sees it exactly as before.
# See the "Firmware" section of README.md for the user-facing note.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FIRMWARE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

# Default to firmware/target. An explicit CARGO_TARGET_DIR follows Cargo's
# semantics: relative paths are resolved against the invocation CWD (which is
# firmware/ for the Heltec scripts and cargo's runner, and PWD for a manual run).
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "$CARGO_TARGET_DIR" in
        /*) TARGET_DIR="$CARGO_TARGET_DIR" ;;
        *) TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;;
    esac
else
    TARGET_DIR="$FIRMWARE_DIR/target"
fi

if [ ! -d "$TARGET_DIR" ]; then
    echo "prune-nested-targets: $TARGET_DIR does not exist; nothing to do"
    exit 0
fi

# Resolve symlinks in the root once, so every candidate can be prefix-checked
# against the same real path the walk uses.
TARGET_DIR="$(cd -P "$TARGET_DIR" && pwd)"

removed=0
while :; do
    mapfile -d '' candidates < <(
        find -P "$TARGET_DIR" -type d -path '*/out/target' -prune -print0 2>/dev/null
    )
    [ "${#candidates[@]}" -eq 0 ] && break

    progress=0
    for dir in "${candidates[@]}"; do
        # Belt and braces: find -P -type d should already guarantee this.
        case "$dir" in
            "$TARGET_DIR"/*) ;;
            *)
                echo "prune-nested-targets: refusing out-of-root path: $dir" >&2
                continue
                ;;
        esac
        echo "prune-nested-targets: removing ${dir#"$TARGET_DIR"/}"
        rm -rf -- "$dir"
        removed=$((removed + 1))
        progress=1
    done
    # Guards against an infinite loop if a path is undeletable.
    [ "$progress" -eq 1 ] || break
done

if [ "$removed" -eq 0 ]; then
    echo "prune-nested-targets: nothing to do"
else
    echo "prune-nested-targets: removed $removed nested out/target tree(s)"
fi
echo "prune-nested-targets: target size now $(du -sh "$TARGET_DIR" | cut -f1)"
