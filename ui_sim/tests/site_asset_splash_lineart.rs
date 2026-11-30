// SPDX-License-Identifier: GPL-3.0-only
//! Guard: the committed `docs/renders/splash-lineart-host-sim.png` must show
//! the **workspace release version**.
//!
//! This rig is the one with a version string baked into its *markup*:
//! `splash_lineart.rs` declares `version_str: "v1.2.3"` so its `slint!{}`
//! block keeps a stable, drift-guard-allow-listed diff against
//! `firmware/src/ui/screens/splash.rs` (which declares `""` and has its
//! wrapper push `MESHCADET_BUILD_VERSION`). That default is a rig constant,
//! not device truth — the render binary overrides it with the workspace
//! version, and this test is what stops the default from ever reaching the
//! committed PNG. See `ui_sim::asset_guard`'s module doc.
//!
//! Regenerate with:
//!
//! ```sh
//! cargo run -p ui_sim --bin splash_lineart_render
//! ```
//!
//! One test per process (Slint's `Platform` singleton — see
//! `splash_lineart.rs`'s module doc).

use std::path::Path;

use ui_sim::asset_guard::assert_committed_asset_shows_workspace_version;
use ui_sim::splash_lineart::{framebuffer_to_rgb_image, SplashLineartFrame, HEIGHT, WIDTH};

#[test]
fn splash_lineart_render_shows_the_workspace_release_version_not_the_rig_default() {
    let frame = SplashLineartFrame::new();
    // Settle `MascotBob`'s 450ms mount-time bob: the guard locates the version
    // line by diffing two renders, so any animation still running between them
    // would widen the diff beyond the version rows (the guard asserts the diff
    // is one contiguous ~8-row band). The committed PNG itself is the
    // generator's own unslept frame — the version line is static, so the
    // comparison is unaffected.
    std::thread::sleep(std::time::Duration::from_millis(500));

    let asset =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/renders/splash-lineart-host-sim.png");

    assert_committed_asset_shows_workspace_version(
        "splash_lineart",
        &asset,
        "cargo run -p ui_sim --bin splash_lineart_render",
        |version| {
            frame.set_version(version);
            framebuffer_to_rgb_image(&frame.render(), WIDTH, HEIGHT)
        },
    );
}
