#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check that a mirrored release directory contains every asset it references.

.github/workflows/pages-deploy.yml mirrors a release's manifest.json, its
per-board images, and (best-effort) update-meta.json into
site/firmware/<tag>/ before publishing Pages. The flasher then fetches those
same-origin files directly, so a manifest/update-meta entry pointing at an
asset the mirror step did not download becomes a 404 mid-flash. This script
walks both JSON contracts and prints one missing path per line, exiting 1 if
anything is missing.

Usage: check-mirrored-release-assets.py <mirror-dir>
"""

import json
import os
import sys


def referenced_assets(dest):
    assets = set()

    with open(os.path.join(dest, "manifest.json"), encoding="utf-8") as handle:
        manifest = json.load(handle)
    for build in manifest.get("builds", []):
        for part in build.get("parts", []):
            path = part.get("path")
            if isinstance(path, str):
                assets.add(path)

    meta_path = os.path.join(dest, "update-meta.json")
    if os.path.isfile(meta_path):
        with open(meta_path, encoding="utf-8") as handle:
            meta = json.load(handle)
        if isinstance(meta.get("app_asset"), str):
            assets.add(meta["app_asset"])
        for build in meta.get("builds", []):
            if isinstance(build, dict) and isinstance(build.get("app_asset"), str):
                assets.add(build["app_asset"])

    return assets


def main(argv):
    if len(argv) != 2:
        print(f"usage: {argv[0]} <mirror-dir>", file=sys.stderr)
        return 2
    dest = argv[1]
    try:
        assets = referenced_assets(dest)
    except (OSError, ValueError, TypeError) as error:
        print(f"check-mirrored-release-assets.py: {error}", file=sys.stderr)
        return 2

    missing = sorted(
        asset for asset in assets if not os.path.isfile(os.path.join(dest, asset))
    )
    for asset in missing:
        print(asset)
    return 1 if missing else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
