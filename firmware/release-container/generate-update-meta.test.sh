#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# firmware/release-container/generate-update-meta.test.sh — smoke test for
# generate-update-meta.sh (docs/adr/0008-nondestructive-update-artifacts.md
# D2's compatibility gate). Exercises the happy path (matching baseline ->
# upgrade_safe:true), the layout-changed path (mismatched baseline ->
# upgrade_safe:false), the fail-loud guards (missing bootloader/partition-table
# input, missing baseline file, and a baseline file with no non-comment hash
# line), and --merge (per-board fragments -> one update-meta.json, including
# the duplicate-board / disagreeing-layout refusals) — all against small
# synthetic fixture bytes in a throwaway tmpdir, never against the real
# firmware/layout-baseline.txt or real build outputs.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
generate="${script_dir}/generate-update-meta.sh"

tmpdir="$(mktemp -d)"
trap 'rm -rf "${tmpdir}"' EXIT

fail() {
  echo "FAIL: $1" >&2
  exit 1
}

json_field() {
  # Minimal dependency-free JSON scalar-field extractor — good enough for
  # this fixed, known-shape schema (no nested objects/arrays to worry about).
  local file="$1" field="$2"
  grep "\"${field}\"" "$file" | sed -E "s/.*\"${field}\"[[:space:]]*:[[:space:]]*\"?([^\",}]*)\"?,?/\1/"
}

# ── Fixture bytes: deliberately small, arbitrary content — this script only
# cares about byte-for-byte concatenation + sha256, not real ESP32 image
# structure. ────────────────────────────────────────────────────────────────
printf 'fake-bootloader-bytes' > "${tmpdir}/bootloader.bin"
printf 'fake-partition-table-bytes' > "${tmpdir}/partition-table.bin"
expected_hash="$(cat "${tmpdir}/bootloader.bin" "${tmpdir}/partition-table.bin" | sha256sum | cut -d' ' -f1)"

# ── 1. Happy path: baseline matches -> upgrade_safe:true ───────────────────
cat > "${tmpdir}/baseline-match.txt" <<EOF
# a comment line, and a blank line below, both must be ignored

${expected_hash}
EOF
out="${tmpdir}/update-meta-tdeck-plus.json"
"$generate" v9.9.9 tdeck-plus "${tmpdir}/bootloader.bin" "${tmpdir}/partition-table.bin" \
  "${tmpdir}/baseline-match.txt" meshcadet-v9.9.9-tdeck-plus-app.bin "$out"
[[ "$(json_field "$out" upgrade_safe)" == "true" ]] || fail "expected upgrade_safe:true on matching baseline"
[[ "$(json_field "$out" layout_hash)" == "$expected_hash" ]] || fail "layout_hash mismatch in output"
[[ "$(json_field "$out" version)" == "v9.9.9" ]] || fail "version not passed through"
[[ "$(json_field "$out" board)" == "tdeck-plus" ]] || fail "board not passed through"
[[ "$(json_field "$out" app_asset)" == "meshcadet-v9.9.9-tdeck-plus-app.bin" ]] || fail "app_asset not passed through"
[[ "$(json_field "$out" app_offset)" == "65536" ]] || fail "app_offset not passed through"
echo "PASS: matching baseline -> upgrade_safe:true"

# ── 2. Layout changed: baseline does NOT match -> upgrade_safe:false ───────
echo "0000000000000000000000000000000000000000000000000000000000000000" > "${tmpdir}/baseline-mismatch.txt"
out="${tmpdir}/update-meta-heltec-v4.json"
"$generate" v9.9.9 heltec-v4 "${tmpdir}/bootloader.bin" "${tmpdir}/partition-table.bin" \
  "${tmpdir}/baseline-mismatch.txt" meshcadet-v9.9.9-heltec-v4-app.bin "$out"
[[ "$(json_field "$out" upgrade_safe)" == "false" ]] || fail "expected upgrade_safe:false on mismatched baseline"
echo "PASS: mismatched baseline -> upgrade_safe:false"

# Merge below needs both boards on the SAME (matching) layout gate.
"$generate" v9.9.9 heltec-v4 "${tmpdir}/bootloader.bin" "${tmpdir}/partition-table.bin" \
  "${tmpdir}/baseline-match.txt" meshcadet-v9.9.9-heltec-v4-app.bin "${tmpdir}/update-meta-heltec-v4.json"

# ── 3. Fail-loud guards ────────────────────────────────────────────────────
if "$generate" v1 tdeck-plus "${tmpdir}/does-not-exist.bin" "${tmpdir}/partition-table.bin" \
  "${tmpdir}/baseline-match.txt" app.bin "${tmpdir}/out-x.json" 2>/dev/null; then
  fail "expected failure on missing bootloader.bin input"
fi
echo "PASS: missing bootloader input fails loudly"

if "$generate" v1 tdeck-plus "${tmpdir}/bootloader.bin" "${tmpdir}/partition-table.bin" \
  "${tmpdir}/does-not-exist-baseline.txt" app.bin "${tmpdir}/out-x.json" 2>/dev/null; then
  fail "expected failure on missing baseline file"
fi
echo "PASS: missing baseline file fails loudly"

printf '# only a comment, no hash line\n' > "${tmpdir}/baseline-empty.txt"
if "$generate" v1 tdeck-plus "${tmpdir}/bootloader.bin" "${tmpdir}/partition-table.bin" \
  "${tmpdir}/baseline-empty.txt" app.bin "${tmpdir}/out-x.json" 2>/dev/null; then
  fail "expected failure on a baseline file with no non-comment hash line"
fi
echo "PASS: comment-only baseline file fails loudly"

# ── 4. Merge: per-board fragments -> one update-meta.json ─────────────────
merged="${tmpdir}/update-meta.json"
"$generate" --merge "${tmpdir}" "$merged"
[[ "$(json_field "$merged" version)" == "v9.9.9" ]] || fail "merged version not carried through"
[[ "$(json_field "$merged" upgrade_safe)" == "true" ]] || fail "merged upgrade_safe should be true (both fragments match the baseline)"
python3 - "$merged" <<'PY' || fail "merged builds[] shape changed"
import json, sys
with open(sys.argv[1], encoding="utf-8") as handle:
    meta = json.load(handle)
assert [b["board"] for b in meta["builds"]] == ["tdeck-plus", "heltec-v4"], meta["builds"]
assert meta["app_asset"] == "meshcadet-v9.9.9-tdeck-plus-app.bin", meta["app_asset"]
assert meta["app_offset"] == 65536, meta["app_offset"]
assert all(b["app_offset"] == 65536 for b in meta["builds"]), meta["builds"]
assert meta["builds"][1]["app_asset"] == "meshcadet-v9.9.9-heltec-v4-app.bin", meta["builds"]
PY
echo "PASS: per-board fragments merge into one update-meta.json with a builds[] array"

# Merge refuses duplicate boards...
cp "${tmpdir}/update-meta-tdeck-plus.json" "${tmpdir}/update-meta-tdeck-plus-copy.json"
if "$generate" --merge "${tmpdir}" "${tmpdir}/merged-dup.json" 2>/dev/null; then
  fail "expected merge to refuse a fragment whose filename doesn't match its board"
fi
rm "${tmpdir}/update-meta-tdeck-plus-copy.json"
echo "PASS: merge refuses a board/filename mismatch"

# ...and refuses fragments whose shared layout gate disagrees.
mkdir -p "${tmpdir}/disagree"
cp "${tmpdir}/update-meta-tdeck-plus.json" "${tmpdir}/disagree/update-meta-tdeck-plus.json"
sed -e 's/"layout_hash": "[0-9a-f]*"/"layout_hash": "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"/' \
  "${tmpdir}/update-meta-heltec-v4.json" > "${tmpdir}/disagree/update-meta-heltec-v4.json"
if "$generate" --merge "${tmpdir}/disagree" "${tmpdir}/merged-disagree.json" 2>/dev/null; then
  fail "expected merge to refuse fragments with different layout_hash values"
fi
echo "PASS: merge refuses per-board fragments with different layout gates"

echo "generate-update-meta.test.sh: all checks passed"
