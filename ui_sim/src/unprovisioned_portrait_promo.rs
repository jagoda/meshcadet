// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the PORTRAIT (Heltec 240x320) unprovisioned
//! screen.
//!
//! The host half of the ADR-0018 D1/D2 split for `unprovisioned`: the
//! firmware compiles exactly one of `firmware/src/ui/screens/unprovisioned.rs`
//! (T-Deck landscape) and `unprovisioned_portrait.rs` (Heltec portrait),
//! selected by the `board-heltec-v4` feature in `screens/mod.rs`. This rig
//! renders the portrait composition at its own frame so it can be reviewed
//! before a flash (`docs/renders/portrait-screens/unprovisioned.png`), and
//! gives `xtask verify-screen-markup-drift` something to bind
//! `unprovisioned_portrait.rs` to — the landscape module has no full-markup
//! rig at all (see that guard's `NO_FULL_COPY_RIG` reason), so this is the
//! first full-copy rig for this screen.
//!
//! It differs from the firmware file in only the two documented ways every
//! full-copy rig differs: the relative import paths and the backdrop binding
//! (the real screen takes a Rust-shared `Image`, this single-consumer rig
//! binds the same asset literal). The mascot and corner-planet `Image`s come
//! from the REAL `motifs.slint` by relative path, so the rig cannot silently
//! render a different asset.
//!
//! Like every other portrait rig there is **no portrait golden baseline**
//! (ADR-0018 D8 is its own change); `tests/portrait_unprovisioned.rs` asserts
//! the frame size, a non-collapsed composition, the wordmark/instruction
//! fit, and that every character of a 64-hex-char device key is painted
//! after wrapping inside the 240px frame — the "no information lost to fit"
//! check for this screen.
//!
//! Slint enforces a process-wide `Platform` singleton, so this rig must run
//! in its own process (one `cargo run --bin portrait_capture unprovisioned`,
//! one integration-test binary).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::PhysicalSize;

/// Portrait unprovisioned rig size — the Heltec first-boot frame (ADR-0018 D1).
pub const WIDTH: u32 = 240;
pub const HEIGHT: u32 = 320;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { CadetIdle, RingedPlanetCorner, SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";

    export component UnprovisionedScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.space-deep;

        // ── One-shot animations (same language as the landscape module) ──────
        // Logo-border glow-in: starts hidden, `init` writes the old static
        // settled alpha, which is the value change that fires the transition.
        in-out property <float> glow_opacity: 0.0;
        animate glow_opacity {
            duration: 1200ms;
            easing: ease-in-out;
        }

        // Whole-screen one-shot entry fade.
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }

        // One-shot "mascot-bob" — the Cadet settles in from a small upward
        // offset instead of popping in flat-footed.
        in-out property <length> mascot_bob_y: -10px;
        animate mascot_bob_y { duration: 450ms; easing: ease-out; }

        init => {
            self.reveal_opacity = 1.0;
            self.glow_opacity = 0.4;
            self.mascot_bob_y = 0px;
        }

        // Properties set from Rust
        in property <string> pubkey_hex;

        // Live stdin RX byte counter — diagnostics builds only. Both the text
        // and its visibility are plain properties so this file needs only one
        // `slint!{}` block; `UnprovisionedScreen::new` turns the row on under
        // `--features diagnostics` and never touches it otherwise.
        in property <string> rx_bytes_str: "";
        in property <bool> diagnostics_visible: false;

        // ── Baked celestial scenery, declared first so it paints BEHIND the
        //    foreground column (Slint z-orders by declaration order). ───────
        SpaceBackdrop {
            source: @image-url("../../firmware/assets/space/starfield_full.png");
            width: parent.width;
            height: parent.height;
        }
        // Ringed planet corner accent — the same shared 40x40 motif, at the
        // portrait frame's own top-right inset.
        RingedPlanetCorner {
            x: parent.width - 40px - 8px;
            y: 8px;
        }

        VerticalLayout {
            width: 100%;
            height: 100%;
            alignment: center;
            padding-left: 12px;
            padding-right: 12px;
            padding-top: 12px;
            spacing: 10px;
            opacity: reveal_opacity;

            // Cadet mascot — hero bitmap, native 64px, centered by
            // arithmetic (robust against the layout's cross-axis
            // distribution). Never scaled with the frame.
            Rectangle {
                width: 100%;
                height: 64px;
                background: transparent;
                CadetIdle {
                    x: (parent.width - self.width) / 2;
                    y: mascot_bob_y;
                }
            }

            // Wordmark, with the one-shot glow border.
            Rectangle {
                width: 100%;
                height: 40px;
                background: transparent;
                border-radius: 12px;
                border-width: 2px;
                border-color: Theme.brand-signal.with-alpha(glow_opacity);

                Text {
                    text: "MeshCadet";
                    font-size: Theme.size-hero; // 28px, same as landscape
                    font-weight: 700;
                    color: Theme.brand-signal;
                    horizontal-alignment: center;
                    vertical-alignment: center;
                }
            }

            // Instruction — exact landscape wording and size.
            Text {
                text: "Ask an admin to connect\nvia USB to set up.";
                font-size: Theme.size-body-lg; // 14px
                color: Theme.text-secondary;
                horizontal-alignment: center;
                wrap: word-wrap;
                width: 100%;
            }

            // Spacer: separates the "what this is" group from the "what the
            // admin needs from it" group.
            Rectangle { height: 6px; background: transparent; }

            // Public key (the admin needs this to add the device as a contact).
            // 10px instead of the landscape 8px.
            Text {
                text: "Device key:";
                font-size: Theme.size-meta; // 10px
                color: Theme.text-muted;
                horizontal-alignment: center;
                width: 100%;
            }
            Text {
                text: pubkey_hex;
                font-size: Theme.size-meta; // 10px (landscape: size-badge 8px)
                color: Theme.text-muted;
                horizontal-alignment: center;
                wrap: word-wrap;
                width: 100%;
            }

            // Live RX counter — not in the layout (and unpainted) unless a
            // diagnostics build turns it on.
            Text {
                text: rx_bytes_str;
                visible: diagnostics_visible;
                font-size: Theme.size-caption; // 9px
                color: Theme.ok;
                horizontal-alignment: center;
                width: 100%;
            }
        }
    }
}

struct UnprovisionedPortraitPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for UnprovisionedPortraitPlatform {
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

/// Render rig for the portrait unprovisioned screen.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process. Callers
/// must ensure exactly one [`UnprovisionedPortraitPromoFrame::new`] runs per
/// process.
pub struct UnprovisionedPortraitPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: UnprovisionedScreenUi,
}

impl UnprovisionedPortraitPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(UnprovisionedPortraitPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = UnprovisionedScreenUi::new().expect("UnprovisionedScreenUi::new");
        ui.show().expect("UnprovisionedScreenUi::show");

        UnprovisionedPortraitPromoFrame { window, ui }
    }

    /// Set the device public key line — the real screen's `set_pubkey_hex`
    /// push.
    pub fn set_pubkey_hex(&self, hex: &str) {
        self.ui.set_pubkey_hex(hex.into());
    }

    /// Turn the diagnostics RX row on with the given text (the portrait
    /// screen's one-block equivalent of the landscape module's
    /// `#[cfg(feature = "diagnostics")]` variant).
    pub fn set_diagnostics(&self, text: &str) {
        self.ui.set_diagnostics_visible(true);
        self.ui.set_rx_bytes_str(text.into());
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
            "portrait unprovisioned frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for UnprovisionedPortraitPromoFrame {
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
