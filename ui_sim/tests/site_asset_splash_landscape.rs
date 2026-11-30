// SPDX-License-Identifier: GPL-3.0-only
//! Guard: the committed T-Deck landing-page splash screenshot must show the
//! **workspace release version**, not a stale or hand-written one.
//!
//! See `ui_sim::asset_guard`'s module doc for the three ways this asset went
//! wrong before (a `v0.8.0` line left behind by two release bumps). This test
//! renders `splash_promo` twice — once at
//! `concat!("v", env!("CARGO_PKG_VERSION"))`, once at a sentinel — and
//! requires the committed PNG to match the first exactly on the version
//! line's rows.
//!
//! Regenerate the asset with:
//!
//! ```sh
//! cargo run -p ui_sim --bin splash_promo_render
//! ```
//!
//! One test per process (Slint's `Platform` singleton — see
//! `splash_promo.rs`'s module doc), hence this file's own binary.

use std::time::Duration;

use ui_sim::asset_guard::assert_committed_asset_shows_workspace_version;
use ui_sim::splash_promo::{framebuffer_to_rgb_image, SplashPromoFrame, HEIGHT, WIDTH};

#[test]
fn site_splash_screenshot_shows_the_workspace_release_version() {
    let frame = SplashPromoFrame::new();
    // `MascotBob`'s 450ms mount-time bob is wall-clock; settle it once here so
    // both guard renders agree about the mascot (the assertion itself only
    // compares the static version rows — see `asset_guard`'s doc).
    std::thread::sleep(Duration::from_millis(500));

    let asset = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../site/assets/screenshot-splash.png");

    assert_committed_asset_shows_workspace_version(
        "splash_promo",
        &asset,
        "cargo run -p ui_sim --bin splash_promo_render",
        |version| {
            frame.set_version(version);
            framebuffer_to_rgb_image(&frame.render(), WIDTH, HEIGHT)
        },
    );
}
