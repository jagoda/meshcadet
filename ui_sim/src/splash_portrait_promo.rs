// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the PORTRAIT (Heltec 240x320) boot splash.
//!
//! The host half of the ADR-0018 D1/D2 split for `splash`: the firmware
//! compiles exactly one of `firmware/src/ui/screens/splash.rs` (T-Deck
//! landscape) and `splash_portrait.rs` (Heltec portrait), selected by the
//! `board-heltec-v4` feature in `screens/mod.rs`. This rig renders the
//! portrait composition at its own frame so it can be reviewed before a
//! flash (`docs/renders/portrait-screens/splash.png`), and gives `xtask
//! verify-screen-markup-drift` something to bind `splash_portrait.rs` to.
//!
//! It differs from the firmware file in only the two documented ways every
//! full-copy rig differs: the relative import paths and the backdrop binding
//! (the real screen takes a Rust-shared `Image`, this single-consumer rig
//! binds the same asset literal). It imports the REAL `theme.slint` /
//! `motifs.slint` by relative path — the portrait horizon asset the screen
//! uses is therefore the same embedded texture, not a rig-local copy.
//!
//! Like `splash_promo.rs` (the landscape promo rig), this renders the
//! screen's **"static-complete" first frame**: logo, wordmark and version
//! fully opaque, no rings. That is what the device shows for the entire
//! bring-up hold, and the ripple has no single frame that reads better as a
//! still. The choreography itself is pinned where it is cheap to pin — the
//! markup's animation durations and the two `UiRuntime` timing constants,
//! with `firmware_core::ui::splash`'s envelope test holding the two frames'
//! timelines in their budgets.
//!
//! There is deliberately **no portrait golden baseline** yet: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change must leave `ui_sim/tests/golden/framebuffers.golden` (the
//! landscape T-Deck oracle) untouched. `tests/portrait_splash.rs` asserts the
//! 240x320 frame, a non-collapsed composition, the wordmark's painted width
//! and its centring, and the measured clearance between the version line and
//! the horizon's first painted row.
//!
//! Slint enforces a process-wide `Platform` singleton, so this rig must run
//! in its own process (one `cargo run --bin portrait_capture splash`, one
//! integration-test binary).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

/// Portrait splash rig size — the Heltec boot frame (ADR-0018 D1).
pub const WIDTH: u32 = 240;
pub const HEIGHT: u32 = 320;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { MascotBob, SpaceBackdrop, PlanetHorizonPortrait } from "../../firmware/src/ui/motifs.slint";

    export component SplashScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`) — the
        // same landscape-sourced texture every other portrait screen draws;
        // see this file's "Art strategy" doc for why it is reused rather
        // than regenerated at 240x320.

        // Full-window dim starfield backdrop — FIRST child of the Window, so
        // it paints behind everything else below (z-bottom). Sized to the
        // portrait frame, exactly like every other portrait composition.
        SpaceBackdrop {
            source: @image-url("../../firmware/assets/space/starfield_full.png");
            width: parent.width;
            height: parent.height;
        }

        // Native 240x72 dim planet-limb + orbit line art, flush with the
        // bottom edge (see this file's "Art strategy" doc for why this is a
        // generated portrait asset rather than a cropped/stretched 320px
        // one). Declared before the content layout so it paints behind it.
        PlanetHorizonPortrait { x: 0px; y: 248px; }

        in property <string> version_str: "";

        // ── Static-complete content — visible from frame one ────────────────
        // Same contract as the landscape arrangement: declared at full
        // opacity, never written by `start_animation()`, no `animate` block.
        in-out property <float> logo_opacity: 1;
        in-out property <float> title_opacity: 1;
        in-out property <float> version_opacity: 1;

        // ── One-shot ripple state — same mechanism as the landscape
        //    arrangement; only the `animate` durations below differ. See this
        //    file's "Re-timing" doc. ─────────────────────────────────────────
        in-out property <float> ripple_active: 0;
        in-out property <float> ring1_size_px: 20;
        in-out property <float> ring1_opacity: 0.85;
        in-out property <float> ring2_size_px: 20;
        in-out property <float> ring2_opacity: 0.85;

        // `iteration-count: -1` (loop forever until dismissal). 1000ms, not
        // the landscape's 850ms: see this file's "Re-timing" doc.
        animate ring1_size_px { duration: 1000ms; easing: ease-out-quad; iteration-count: -1; }
        animate ring1_opacity { duration: 1000ms; easing: ease-out-quad; iteration-count: -1; }
        animate ring2_size_px { duration: 1000ms; delay: 300ms; easing: ease-out-quad; iteration-count: -1; }
        animate ring2_opacity { duration: 1000ms; delay: 300ms; easing: ease-out-quad; iteration-count: -1; }

        VerticalLayout {
            padding-top: 56px;
            spacing: 8px;

            logo_area := Rectangle {
                height: 104px;
                background: transparent;

                // Radio logo + radar rings, confined to the LEFT half of
                // `logo_area`, with the Cadet filling the right half — the
                // landscape arrangement's reading order, kept at 240px.
                icon_box := Rectangle {
                    x: 0px;
                    width: parent.width / 2;
                    height: parent.height;
                    background: transparent;

                    // Two staggered radar "ping" rings, expanding + fading
                    // around the logo. Gated fully transparent by
                    // `ripple_active` until the ripple starts.
                    Rectangle {
                        opacity: ripple_active;
                        width: ring1_size_px * 1px;
                        height: ring1_size_px * 1px;
                        x: (parent.width - self.width) / 2;
                        y: (parent.height - self.height) / 2;
                        border-radius: self.width / 2;
                        border-width: 2px;
                        border-color: Theme.brand-signal.with-alpha(ring1_opacity);
                        background: transparent;
                    }
                    Rectangle {
                        opacity: ripple_active;
                        width: ring2_size_px * 1px;
                        height: ring2_size_px * 1px;
                        x: (parent.width - self.width) / 2;
                        y: (parent.height - self.height) / 2;
                        border-radius: self.width / 2;
                        border-width: 2px;
                        border-color: Theme.brand-signal.with-alpha(ring2_opacity);
                        background: transparent;
                    }

                    // 20px = `Theme.icon-lg`, an `EMOJI_SIZES` member — see
                    // `splash.rs`'s module doc ("Font-size choice").
                    Text {
                        text: "📻";
                        font-size: Theme.icon-lg;
                        color: Theme.text-primary;
                        horizontal-alignment: center;
                        vertical-alignment: center;
                        width: parent.width;
                        height: parent.height;
                        opacity: logo_opacity;
                    }
                }

                // Cadet mascot, beside the radio logo — centered within the
                // RIGHT half of `logo_area`. `MascotBob` defaults to the idle
                // pose and fires its own one-shot bob-in on mount.
                MascotBob {
                    x: parent.width / 2 + (parent.width / 2 - self.width) / 2;
                    y: (parent.height - self.height) / 2;
                }
            }

            Text {
                text: "MeshCadet";
                opacity: title_opacity;
                font-size: Theme.size-display; // 22px
                font-weight: 700;
                color: Theme.brand-signal;
                horizontal-alignment: center;
            }

            // Flexible gap: the wordmark + hero mark read as the top group,
            // the version is a footer — see this file's "Composition" doc.
            Rectangle { vertical-stretch: 1.0; }

            Text {
                text: version_str;
                opacity: version_opacity;
                font-size: Theme.size-preview; // 11px
                color: Theme.text-muted;
                horizontal-alignment: center;
            }

            // Reserve the 72px horizon band (plus the 8px layout spacing
            // above it) so the version line never lands on the line art.
            // `ui_sim/tests/portrait_splash.rs` measures the actual painted
            // rows and fails if the clearance ever collapses.
            Rectangle { height: 66px; }
        }
    }
}

struct SplashPortraitPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for SplashPortraitPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn cursor_flash_cycle(&self) -> Duration {
        Duration::ZERO
    }
}

/// Render rig for the portrait boot splash.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process. Callers
/// must ensure exactly one [`SplashPortraitPromoFrame::new`] runs per process.
pub struct SplashPortraitPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: SplashScreenUi,
}

impl SplashPortraitPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(SplashPortraitPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = SplashScreenUi::new().expect("SplashScreenUi::new");
        ui.show().expect("SplashScreenUi::show");

        SplashPortraitPromoFrame { window, ui }
    }

    /// Set the version line — the real screen's `set_version()` push.
    pub fn set_version(&self, version: &str) {
        self.ui.set_version_str(version.into());
    }

    /// Fire the ripple exactly as `SplashScreen::start_animation` does
    /// (`ripple_active` reveal + each ring's end size/opacity in one batch).
    /// The rig does not render mid-ring frames — this exists so the tests can
    /// prove the ripple is wired (not dead animation state) without sleeping
    /// through a wall-clock cycle.
    pub fn start_ripple(&self, end_size_px: f32) {
        self.ui.set_ripple_active(1.0);
        self.ui.set_ring1_size_px(end_size_px);
        self.ui.set_ring1_opacity(0.0);
        self.ui.set_ring2_size_px(end_size_px);
        self.ui.set_ring2_opacity(0.0);
    }

    /// Current `ripple_active` value (0 before `start_ripple`).
    pub fn ripple_active(&self) -> f32 {
        self.ui.get_ripple_active()
    }

    /// Advance Slint's animation clock and render one frame at 240x320.
    pub fn render(&self) -> Vec<Rgb565Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();

        let mut framebuffer = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
        let rendered = self.window.draw_if_needed(|renderer| {
            renderer.render(&mut framebuffer, WIDTH as usize);
        });
        assert!(
            rendered,
            "portrait splash frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for SplashPortraitPromoFrame {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert a rendered RGB565 framebuffer to an `image::RgbImage` (RGB8) for
/// PNG export — same conversion every other `ui_sim` render module
/// duplicates locally.
pub fn framebuffer_to_rgb_image(
    framebuffer: &[Rgb565Pixel],
    width: u32,
    height: u32,
) -> image::RgbImage {
    let mut img = image::RgbImage::new(width, height);
    for (i, px) in framebuffer.iter().enumerate() {
        let r5 = (px.0 >> 11) & 0x1F;
        let g6 = (px.0 >> 5) & 0x3F;
        let b5 = px.0 & 0x1F;
        let r8 = ((r5 << 3) | (r5 >> 2)) as u8;
        let g8 = ((g6 << 2) | (g6 >> 4)) as u8;
        let b8 = ((b5 << 3) | (b5 >> 2)) as u8;
        let x = (i as u32) % width;
        let y = (i as u32) / width;
        img.put_pixel(x, y, image::Rgb([r8, g8, b8]));
    }
    img
}
