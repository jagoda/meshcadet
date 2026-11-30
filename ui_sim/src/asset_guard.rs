// SPDX-License-Identifier: GPL-3.0-only
//! Committed-asset guard: a checked-in splash PNG must be a render at the
//! **workspace release version**, not at a literal baked into a rig.
//!
//! # The defect this closes
//!
//! Three different ways a committed splash PNG can stop telling the truth,
//! all of which shipped at least once:
//!
//! 1. **A hand-written literal.** `portrait_capture` used to call
//!    `set_version` with a made-up `v<semver> (<short-sha>)` string. No build
//!    emits that shape — a release passes `MESHCADET_RELEASE_VERSION` (the
//!    `vX.Y.Z` tag) and a dev build passes a bare short SHA — so the image
//!    carried a semver the workspace was never at, beside a commit hash that
//!    does not exist in this repository.
//! 2. **A rig's markup default.** `splash_lineart`'s component declares
//!    `version_str: "v1.2.3"` so its `slint!{}` block keeps one stable,
//!    drift-guard-allow-listed diff against `splash.rs`. A render path that
//!    forgets to override it writes `v1.2.3` into the PNG.
//! 3. **Plain staleness.** The literal-free seam
//!    (`concat!("v", env!("CARGO_PKG_VERSION"))`) is only correct if the asset
//!    is regenerated after a release bump. `site/assets/screenshot-splash.png`
//!    sat at `v0.8.0` through the 0.9.0, 0.10.0, 0.11.0 and 0.12.0 bumps
//!    because nothing failed when it went stale.
//!
//! The golden-framebuffer gate cannot catch any of these: it hashes the
//! *rig*, and it deliberately pins a sentinel version
//! (`golden::SPLASH_GOLDEN_VERSION`) so a release bump does not move the
//! hash. The gap is between the rig and the committed file, and that is what
//! this module's one assertion covers.
//!
//! # How it works without reading text out of pixels
//!
//! The version line is the only thing on the splash painted in
//! `Theme.text-muted` (`theme.slint`'s `#606870`) — `ui_sim/tests/
//! portrait_splash.rs` already relies on that to measure the line, and this
//! guard reuses it to locate the version rows. Deliberately not a
//! whole-frame diff: the backdrop's star twinkle and `MascotBob`'s wall-clock
//! animation both move pixels, so a frame-to-frame diff is neither
//! animation-safe nor timing-stable, while the version line is static.
//!
//! Non-vacuity is checked separately: the same rig is rendered once more at
//! [`SENTINEL_VERSION_LINE`] (a string that is deliberately not a version and
//! never reaches a PNG) and must differ inside the detected band. If
//! `set_version` ever stops painting, the guard fails instead of passing on an
//! empty comparison.
//!
//! Callers live one per `Platform` per process (Slint's singleton rule), so
//! each rig gets its own `tests/site_asset_*.rs` integration-test binary.

use std::path::Path;

use image::RgbImage;

/// The version line a committed splash asset must show: `v` + the workspace
/// version, i.e. exactly what `MESHCADET_RELEASE_VERSION` carries on a
/// release build (`release.yml` passes the `vX.Y.Z` tag).
pub const WORKSPACE_VERSION_LINE: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// A deliberately different version line, used only to prove the guard's
/// comparison is version-sensitive. Never written to a PNG.
pub const SENTINEL_VERSION_LINE: &str = "version-guard";

/// `Theme.text-muted` (`firmware/src/ui/theme.slint`: `#606870`) — the token
/// the version line is painted in, and nothing else on the splash uses it.
const VERSION_LINE_COLOR_HEX: (u8, u8, u8) = (0x60, 0x68, 0x70);

/// The RGB8 value the framebuffer's RGB565 round-trip produces for
/// `VERSION_LINE_COLOR_HEX` (bit-replicated expansion, the same way
/// `framebuffer_to_rgb_image` widens a channel).
fn version_line_rgb8() -> [u8; 3] {
    let (r, g, b) = VERSION_LINE_COLOR_HEX;
    let expand = |v: u8, bits: u32| {
        let shifted = v >> (8 - bits);
        (shifted << (8 - bits)) | (shifted >> (2 * bits - 8))
    };
    [expand(r, 5), expand(g, 6), expand(b, 5)]
}

/// Assert the committed asset at `asset` shows [`WORKSPACE_VERSION_LINE`].
///
/// `render_with_version` must set the rig's version line and return the
/// encoded frame — the same `set_version` + `render` +
/// `framebuffer_to_rgb_image` recipe the asset's own `cargo run --bin …`
/// generator uses.
///
/// `regenerate_with` is the exact command printed when the assertion fails.
pub fn assert_committed_asset_shows_workspace_version<F>(
    rig: &str,
    asset: &Path,
    regenerate_with: &str,
    render_with_version: F,
) where
    F: Fn(&str) -> RgbImage,
{
    let expected = render_with_version(WORKSPACE_VERSION_LINE);
    let (w, h) = expected.dimensions();
    let muted = version_line_rgb8();

    // Locate the version line: rows painted in `text-muted`.
    let mut rows: Vec<u32> = Vec::new();
    for y in 0..h {
        if (0..w).any(|x| expected.get_pixel(x, y).0 == muted) {
            rows.push(y);
        }
    }

    assert!(
        !rows.is_empty(),
        "{rig}: no pixel of the render at {WORKSPACE_VERSION_LINE:?} uses \
         Theme.text-muted {VERSION_LINE_COLOR_HEX:?} — the version line is not \
         being painted (was it removed or recoloured?), so this guard cannot \
         verify {asset:?}.",
        asset = asset.display()
    );

    // Glyph rows at 11px are not all painted at full intensity (stem rows hit
    // `text-muted` exactly, the antialiased rows in between do not), so the
    // band is `min..=max` of one CLUSTER of muted rows, not a contiguous run.
    // A gap wider than one glyph band (12px here, band ~8) means a second
    // element started using the token.
    const MAX_INTRA_BAND_GAP: u32 = 12;
    let mut clusters: Vec<Vec<u32>> = Vec::new();
    for y in rows {
        match clusters.last_mut() {
            Some(last) if y - *last.last().unwrap() <= MAX_INTRA_BAND_GAP => last.push(y),
            _ => clusters.push(vec![y]),
        }
    }
    assert_eq!(
        clusters.len(),
        1,
        "{rig}: the version-line colour appears in {} separate row clusters \
         ({clusters:?}); the splash is supposed to paint `text-muted` only for \
         the version line, in one band.",
        clusters.len()
    );
    let rows = clusters.remove(0);
    let band = rows[0]..=rows[rows.len() - 1];
    let band_height = band.end() - band.start() + 1;
    assert!(
        (6..=24).contains(&band_height),
        "{rig}: the version line's band is {band_height} rows tall ({band:?}); \
         an 11px glyph band is ~8 rows. The row detection is wrong, or \
         something larger than the version line is painted in `text-muted`."
    );

    // Non-vacuity: a different version string must change pixels inside the
    // band. Without this, a rig that stopped painting `version_str` would let
    // any committed asset pass.
    let sentinel = render_with_version(SENTINEL_VERSION_LINE);
    assert_eq!(
        (sentinel.width(), sentinel.height()),
        (w, h),
        "{rig}: the two guard renders disagree about frame size"
    );
    let sensitive = band
        .clone()
        .any(|y| (0..w).any(|x| expected.get_pixel(x, y) != sentinel.get_pixel(x, y)));
    assert!(
        sensitive,
        "{rig}: rendering {SENTINEL_VERSION_LINE:>15?} instead of \
         {WORKSPACE_VERSION_LINE:?} changed nothing in the version-line band \
         {band:?} — the rig no longer paints `version_str`, so this guard \
         cannot verify {asset:?}.",
        asset = asset.display()
    );

    let committed = image::open(asset)
        .unwrap_or_else(|e| {
            panic!(
                "{rig}: cannot read committed asset {}: {e}",
                asset.display()
            )
        })
        .to_rgb8();
    assert_eq!(
        (committed.width(), committed.height()),
        (w, h),
        "{rig}: committed asset {} is {}x{}, but the rig renders {w}x{h}. The \
         site CSS assumes 240x320 portrait / 320x240 landscape — do not commit \
         a differently-sized frame.",
        asset.display(),
        committed.width(),
        committed.height()
    );

    for y in band.clone() {
        for x in 0..w {
            let want = expected.get_pixel(x, y);
            let got = committed.get_pixel(x, y);
            if want != got {
                panic!(
                    "{rig}: committed asset {} does not show the workspace \
                     version line {WORKSPACE_VERSION_LINE:?}.\n  \
                     first differing pixel: x={x}, y={y}\n  \
                     render at {WORKSPACE_VERSION_LINE:?}: {want:?}\n  \
                     committed asset:              {got:?}\n  \
                     version band: rows {band:?}\n\
                     Regenerate with: {regenerate_with}\n\
                     If that command still leaves this failing, the rig is \
                     painting a version string that is not \
                     `concat!(\"v\", env!(\"CARGO_PKG_VERSION\"))`.",
                    asset.display()
                );
            }
        }
    }
}
