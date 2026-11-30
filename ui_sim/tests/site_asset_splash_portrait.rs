// SPDX-License-Identifier: GPL-3.0-only
//! Guard: BOTH committed copies of the Heltec portrait splash — the review
//! render under `docs/renders/portrait-screens/` and its byte-for-byte
//! `site/assets/heltec-*.png` copy — must show the **workspace release
//! version**.
//!
//! This is the asset that carried a hand-written `v<semver> (<short-sha>)`
//! literal for two releases, with a commit hash that does not exist in this
//! repository beside it. See `ui_sim::asset_guard`'s module doc.
//!
//! Regenerate (then copy) with:
//!
//! ```sh
//! cargo run -p ui_sim --bin portrait_capture -- splash
//! cp docs/renders/portrait-screens/splash.png site/assets/heltec-splash.png
//! ```
//!
//! One test per process (Slint's `Platform` singleton — see
//! `splash_portrait_promo.rs`'s module doc).

use std::path::Path;
use std::time::Duration;

use ui_sim::asset_guard::assert_committed_asset_shows_workspace_version;
use ui_sim::splash_portrait_promo::{
    framebuffer_to_rgb_image, SplashPortraitPromoFrame, HEIGHT, WIDTH,
};

#[test]
fn heltec_splash_renders_and_their_site_copy_show_the_workspace_release_version() {
    let frame = SplashPortraitPromoFrame::new();
    // The capture sleeps 500ms to settle the 450ms mascot bob-in and the
    // 200ms entry fade; mirror it so the guard renders the same composition.
    std::thread::sleep(Duration::from_millis(500));

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let origin = manifest.join("../docs/renders/portrait-screens/splash.png");
    let site_copy = manifest.join("../site/assets/heltec-splash.png");

    for (asset, regenerate) in [
        (
            &origin,
            "cargo run -p ui_sim --bin portrait_capture -- splash",
        ),
        (
            &site_copy,
            "cargo run -p ui_sim --bin portrait_capture -- splash && \
             cp docs/renders/portrait-screens/splash.png site/assets/heltec-splash.png",
        ),
    ] {
        assert_committed_asset_shows_workspace_version(
            "splash_portrait_promo",
            asset,
            regenerate,
            |version| {
                frame.set_version(version);
                framebuffer_to_rgb_image(&frame.render(), WIDTH, HEIGHT)
            },
        );
    }
}
