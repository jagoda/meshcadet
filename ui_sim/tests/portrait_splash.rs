// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the PORTRAIT boot splash composition lays out.
//!
//! There is deliberately **no portrait golden baseline** here: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change's hard constraint is that
//! `ui_sim/tests/golden/framebuffers.golden` stays untouched (the landscape
//! T-Deck oracle). This test renders the portrait arrangement the way the
//! golden rigs render theirs and checks the invariants a layout or
//! art-placement regression would break:
//!
//! 1. the frame is 240x320 and the composition painted;
//! 2. the "MeshCadet" wordmark is painted, comfortably inside 240px, and
//!    horizontally centred (a theme/type-scale change that overflows the
//!    portrait width fails here rather than at the owner's review);
//! 3. the version line clears the horizon line art by the landscape
//!    composition's own 7px minimum — the measured equivalent of
//!    `splash.rs`'s "if the horizon motif overlaps the version string, hold"
//!    abort condition;
//! 4. the ripple is wired: `ripple_active` is 0 on the static-complete frame
//!    and 1 after the wrapper's start sequence, and the 90px ring end size
//!    fits the 120px icon box / 104px logo area it is drawn in.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/splash_portrait_promo.rs`'s module doc).

use std::collections::HashSet;

use slint::platform::software_renderer::Rgb565Pixel;

use ui_sim::splash_portrait_promo::{SplashPortraitPromoFrame, HEIGHT, WIDTH};

/// Expand a `#rrggbb` theme literal the way RGB565 quantisation + the
/// software renderer's 5/6/5 → 8/8/8 expansion does, so a test can match
/// glyph pixels drawn in that token's colour exactly. Copied from the
/// `framebuffer_to_rgb_image` conversion every render module uses.
fn theme_rgb565(hex: &str) -> (u8, u8, u8) {
    let v = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
    let (r5, g6, b5) = (v(0) >> 3, v(2) >> 2, v(4) >> 3);
    (
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    )
}

fn pixel(fb: &[Rgb565Pixel], x: u32, y: u32) -> (u8, u8, u8) {
    let px = fb[(y * WIDTH + x) as usize];
    let (r5, g6, b5) = ((px.0 >> 11) & 0x1F, (px.0 >> 5) & 0x3F, px.0 & 0x1F);
    (
        ((r5 << 3) | (r5 >> 2)) as u8,
        ((g6 << 2) | (g6 >> 4)) as u8,
        ((b5 << 3) | (b5 >> 2)) as u8,
    )
}

/// Contiguous row bands (first row, last row, min x, max x, pixel count) of
/// pixels exactly matching `rgb` — the same "measure the painted rows"
/// technique `ui_sim/tests/splash_lineart.rs` uses.
fn bands(fb: &[Rgb565Pixel], rgb: (u8, u8, u8), y_lo: u32, y_hi: u32) -> Vec<(u32, u32, u32, u32)> {
    let mut out: Vec<(u32, u32, u32, u32)> = Vec::new();
    for y in y_lo..y_hi.min(HEIGHT) {
        let xs: Vec<u32> = (0..WIDTH).filter(|&x| pixel(fb, x, y) == rgb).collect();
        let Some((&lo, &hi)) = xs.first().zip(xs.last()) else {
            continue;
        };
        match out.last_mut() {
            Some(last) if last.1 + 1 == y => {
                last.1 = y;
                last.2 = last.2.min(lo);
                last.3 = last.3.max(hi);
            }
            _ => out.push((y, y, lo, hi)),
        }
    }
    out
}

// `RING_END_SIZE_PX` and the two frame dimensions it is checked against are
// all constants, so the arithmetic assertions below are statically true. Kept
// as runtime `assert!`s (same reasoning as
// `firmware_core::ui::splash`'s `min_and_max_stay_within_the_acceptance_envelope`):
// this test is pinning a coordination invariant against the firmware wrapper's
// own constant, which cannot be referenced from the host crate — a test
// failure naming the value is the useful signal.
#[test]
#[allow(clippy::assertions_on_constants)]
fn portrait_splash_renders_at_240x320_with_measured_legibility_and_clearance() {
    let frame = SplashPortraitPromoFrame::new();
    // A 16-character WIDTH-STRESS FIXTURE, deliberately not shaped like a
    // version and carrying no commit hash. It stands in for the longest real
    // payload (`vX.Y.Z` from a release, or a 7-char dev short SHA) so the
    // width and clearance assertions below are bounds, not best cases — while
    // keeping every fake-looking version string out of this crate, where one
    // could be copied into a capture (the committed renders carry the real
    // `v<workspace version>`, guarded by `tests/site_asset_splash_*.rs`).
    // Test-only: this file asserts, it never writes a PNG.
    frame.set_version("0123456789 abcde");

    // The static-complete frame has no ripple yet; the mascot's 450ms bob-in
    // must be settled before measuring.
    assert_eq!(
        frame.ripple_active(),
        0.0,
        "the splash must start with the rings fully gated (static-complete frame)"
    );
    std::thread::sleep(std::time::Duration::from_millis(500));

    let fb = frame.render();
    assert_eq!(
        fb.len(),
        (WIDTH * HEIGHT) as usize,
        "portrait frame must render at 240x320"
    );
    assert_eq!((WIDTH, HEIGHT), (240, 320));

    let colours: HashSet<u16> = fb.iter().map(|px| px.0).collect();
    assert!(
        colours.len() > 16,
        "portrait splash painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );

    // ── Wordmark: inside the frame, centred, and wide enough to read ───────
    // The brand-signal token is also the Cadet's visor colour, so the
    // measurement is restricted to the band below the 104px logo area
    // (56px padding-top + 104px logo_area = 160) where only the wordmark can
    // be brand-signal.
    let brand = theme_rgb565("00b4ff");
    let wordmark = bands(&fb, brand, 160, 220);
    assert_eq!(
        wordmark.len(),
        1,
        "expected exactly one wordmark row band in 160..220, found {wordmark:?}"
    );
    let (w_top, w_bottom, w_left, w_right) = wordmark[0];
    let (w_width, w_centre) = (w_right - w_left + 1, (w_left + w_right) / 2);
    assert!(
        (100..=160).contains(&w_width),
        "22px \"MeshCadet\" should measure ~119px at the on-device font; measured {w_width}px"
    );
    assert!(
        w_width < WIDTH - 32,
        "wordmark ({w_width}px) must leave at least a 16px margin each side of {WIDTH}px"
    );
    assert!(
        w_centre.abs_diff(WIDTH / 2) <= 3,
        "wordmark centre {w_centre} must be centred on the {WIDTH}px frame (±3px)"
    );
    assert!(
        w_bottom - w_top >= 12,
        "wordmark rows {w_top}..{w_bottom} look clipped (fewer than 12 painted rows)"
    );

    // ── Version line: legible, above the horizon's first painted row ───────
    // `text-muted` is the version line's token and nothing else on this
    // screen uses it.
    let muted = theme_rgb565("606870");
    let version = bands(&fb, muted, w_bottom + 1, HEIGHT);
    assert_eq!(
        version.len(),
        1,
        "expected exactly one version-line row band, found {version:?}"
    );
    let (v_top, v_bottom, v_left, v_right) = version[0];
    assert!(
        v_bottom > v_top + 2,
        "version line rows {v_top}..{v_bottom} are not legible glyph pixels"
    );
    assert!(
        v_right - v_left + 1 < WIDTH - 32,
        "version line ({left}..{right}) must not run into the frame edge",
        left = v_left,
        right = v_right
    );
    // The horizon band is placed at y=248 and its orbit stroke crests at row
    // 6 of the 72px asset (`generate_assets.py::gen_planet_horizon_portrait`
    // preserves the landscape asset's crest row), so its first painted pixel
    // is row 254. The landscape composition's own measured rule is >= 7px of
    // clearance between the version's last painted row and that first row.
    const HORIZON_BAND_Y: u32 = 248;
    const ORBIT_CREST_ROW: u32 = 6;
    let first_horizon_row = HORIZON_BAND_Y + ORBIT_CREST_ROW;
    assert!(
        first_horizon_row.saturating_sub(v_bottom) >= 7,
        "version line's last painted row ({v_bottom}) must clear the horizon's first \
         painted row ({first_horizon_row}) by >= 7px"
    );
    assert!(
        first_horizon_row < HEIGHT,
        "the horizon band must start inside the {HEIGHT}px frame"
    );

    // ── Ripple wiring + geometry ───────────────────────────────────────────
    // The wrapper's `RING_END_SIZE_PX` is 90 — mirrored here (the firmware
    // crate is not a host dependency). It must fit the half-width icon box
    // the rings are drawn in and the logo area's height, or the ping clips.
    const RING_END_SIZE_PX: u32 = 90;
    const LOGO_AREA_HEIGHT: u32 = 104;
    assert!(
        RING_END_SIZE_PX <= WIDTH / 2,
        "the {RING_END_SIZE_PX}px ring must fit the {half}px half-width icon box",
        half = WIDTH / 2
    );
    assert!(
        RING_END_SIZE_PX <= LOGO_AREA_HEIGHT,
        "the {RING_END_SIZE_PX}px ring must fit the {LOGO_AREA_HEIGHT}px logo area"
    );
    frame.start_ripple(RING_END_SIZE_PX as f32);
    assert_eq!(
        frame.ripple_active(),
        1.0,
        "start_ripple must reveal the rings (ripple_active) — the choreography is \
         otherwise dead animation state"
    );
}
