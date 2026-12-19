// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for this UI's outer-space theme's
//! image-asset pipeline.
//!
//! # Why this crate exists
//!
//! `firmware/` is a DETACHED Cargo workspace that cross-compiles for
//! `xtensa-esp32s3-espidf` under the `esp` toolchain (`esp-idf-svc`/
//! `esp-idf-hal` do not build for the host) — see `firmware/Cargo.toml`'s own
//! doc comment. That means the firmware crate itself can never be exercised
//! by a host-native `cargo test`, so there is no way to *see* whether a given
//! `slint::slint!{}` markup change actually renders correctly short of
//! flashing real hardware — exactly the on-hardware step this project's
//! design constraint forbids. This crate is the walking skeleton's
//! host-sim answer: it links against plain `slint` (software-renderer only,
//! no esp deps) and imports the REAL `firmware/src/ui/theme.slint` by
//! relative path (not a fork — single source of truth), so it can prove, on
//! the host, that:
//!
//! 1. **PRIMARY embed path** — `Image` + `@image-url(...)` referencing the
//!    real `firmware/assets/space/*.png` files, compiled to raw pixel data
//!    by `SLINT_EMBED_RESOURCES=embed-for-software-renderer`
//!    (`ui_sim/.cargo/config.toml`) — the SAME mechanism
//!    `firmware/src/ui/screens/unprovisioned.rs` ships in production
//!    (`firmware/.cargo/config.toml` sets the identical env var for the esp
//!    target build). Exercised here by the starfield + corner-planet images.
//! 2. **FALLBACK embed path** — a build.rs-generated RGB565 byte array
//!    (`build.rs` in this crate) fed to a runtime `SharedPixelBuffer<Rgb8Pixel>`
//!    + `slint::Image::from_rgb8`, set as an `in property <image>` — exercised
//!      here by the small "moon" swatch standing in for the mascot position.
//!
//! Both paths render into the SAME one-frame host-sim capture
//! (`render_host_sim_frame`), proving both compile AND actually paint pixels
//! (not just "compiles") before the motif-library + 7-screen
//! fan-out. `src/main.rs` writes that frame to
//! `docs/renders/unprovisioned-space-host-sim.png` — the human-visible
//! deliverable; `tests` below assert on the raw pixel buffer so a future
//! regression (e.g. an accidentally-blank image) fails `cargo test`, not
//! just a visual review.
//!
//! This is deliberately NOT a pixel-for-pixel mirror of
//! `unprovisioned.rs`'s full markup (it omits the mascot-bob/glow-in
//! animations and the wordmark/instruction text, which are pure-Slint
//! `Text`/`animate` features already proven by every other themed screen) —
//! it isolates exactly the one previously-unproven mechanism this crate
//! exists to de-risk: images through the inline macro, primary AND fallback.
//!
//! # Deterministic host rendering
//!
//! Every Slint `Platform` installed by this crate overrides
//! `cursor_flash_cycle()` to return `Duration::ZERO`. Slint's default
//! 1000 ms cycle toggles a focused `TextInput` caret every 500 ms of
//! wall-clock time, so pixel comparisons across a sleep (and the golden
//! framebuffer gate) could otherwise catch the caret in opposite blink
//! phases on identical markup. Disabling the cycle leaves the caret steadily
//! visible; the firmware's own platform keeps Slint's default blink.

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{Image, PhysicalSize, Rgb8Pixel, SharedPixelBuffer};

mod fallback_image {
    include!(concat!(env!("OUT_DIR"), "/fallback_image.rs"));
}

/// The real on-device `MeshCadetEmoji` bitmap font — see that module's own
/// doc for how it's generated. `register_device_font` below is the public
/// entry point every promo/host-sim screenshot rig uses.
mod emoji_font;

/// Register the real on-device `MeshCadetEmoji` bitmap font on `window`,
/// mirroring `firmware/src/ui/platform.rs::TDeckPlatform::install`'s
/// registration exactly — same font, same "registered first, before any
/// component init" ordering, so the renderer's first-registered-wins
/// fallback resolves every text run against it regardless of what
/// `SLINT_EMBED_TEXTURES`'s compile-time host-fontconfig bake managed to
/// embed for that literal.
///
/// # Contract
/// Callers MUST call this immediately after
/// `slint::platform::set_platform(...)` and BEFORE constructing/showing the
/// screen's Slint component (`Ui::new()` / `.show()`) — Slint resolves each
/// `Text` element's font at component-init time, so a call after `.show()`
/// misses those init-time runs. `build.rs::lint_font_provisioning` enforces
/// this ordering at build time for every promo/host-sim screenshot
/// entrypoint this crate ships — see that function's doc for why the
/// compile-time bake alone is a silent-glyph-drop hazard.
pub fn register_device_font(window: &Rc<MinimalSoftwareWindow>) {
    window
        .renderer()
        .register_bitmap_font(emoji_font::emoji_bitmap_font());
}

/// Process-wide counting allocator for `ui_sim`'s Slint-rendering rigs —
/// the render-path allocation
/// hook for the UI perf-pass baseline. See `alloc_count.rs`'s module doc for why installing this here is
/// safe for every existing `ui_sim` binary (a transparent `System`
/// passthrough, only counted) and how it differs from `ui_perf`'s own
/// counting allocator (separate crate, separate process, separate subject).
pub mod alloc_count;

/// Committed-asset guard: a checked-in splash PNG must be a render at the
/// workspace release version. See its own module doc (and the
/// `tests/site_asset_*.rs` binaries that call it).
pub mod asset_guard;

#[global_allocator]
static GLOBAL_ALLOC: alloc_count::CountingAllocator = alloc_count::CountingAllocator;

/// Host redraw-scope (dirty-region) rig. See its own module doc.
pub mod perf_profile;

/// M2 host-sim render rig — proves the
/// shared `firmware/src/ui/motifs.slint` asset+motion-helper library, as
/// opposed to this file's M1 walking-skeleton proof above. See that
/// module's own doc for why it is a separate component/render path rather
/// than an extension of `HostSimUi` below.
pub mod motif_library;

/// Host-sim render rig —
/// proves the `compose.rs` Send button's `star-gold` affordance +
/// `RocketOnSend` one-shot + auto-reset `Timer`. See that module's own doc
/// for why it is a separate, narrower component/render path.
pub mod compose_send;

/// Host-sim render rig —
/// proves `meshcadet-room-firmware-post-and-notify` Phase B's read-only
/// compose indicator (disabled Send button + banner) for a room a session
/// can't post to. See that module's own doc for why it is a separate,
/// narrower component/render path.
pub mod compose_read_only_promo;

/// Host-sim render rig —
/// proves `gps_status.rs`'s `StatusRow.icon-kind` selector correctly
/// switches between the `RingedPlanetCorner` ("location") and `Comet`
/// ("signal") motifs. See that module's own doc for why it is a separate,
/// narrower component/render path.
pub mod gps_status_rows;

/// Diagnostic render rig proving the `ContactRow`
/// per-row badge and tab-bar aggregate badge from `contact_list.rs` actually
/// paint a visible badge over their surrounding backgrounds. See that
/// module's own doc for why it is a separate, narrower component/render
/// path.
pub mod contact_badges;

/// Host-sim render
/// rig — verbatim copy of `splash.rs`'s markup, proving the full-window
/// `SpaceBackdrop` + bottom-anchored `PlanetHorizon` line art does not
/// overlap/obscure the wordmark or version string (this check's abort
/// condition). See that module's own doc for why it is a separate, narrower
/// component/render path.
pub mod splash_lineart;

/// Host-sim render rig —
/// proves the full-window `SpaceBackdrop` composites correctly underneath a
/// translucent list row, a transparent content pane, and a translucent
/// bottom action bar with an opaque button pill — the mechanism
/// `contact_list.rs`/`message_view.rs`/`compose.rs` all newly rely on. See
/// that module's own doc for why it is a separate, narrower component/render
/// path.
pub mod list_pane_backdrop;

/// Host-sim render rig — proves `lock.rs`'s screen-lock overlay renders its
/// four named states correctly (locked / wrong-PIN / backing-off /
/// unread-badge). See that module's own doc for why it is a separate,
/// narrower component/render path.
pub mod lock_screen;

/// Host-sim render rig —
/// proves the standalone `SignalMeter` widget (`ui/signal_meter.slint`,
/// ADR-0010 / `meshcadet-signal-meter` campaign) renders its direct-only
/// ring at level 0 and the correct filled-bar count at levels 1..=5. See
/// that module's own doc for why it is a separate, narrower component/render
/// path.
pub mod signal_meter;

/// Host-sim render rig —
/// proves the standalone `BatteryIndicator` widget
/// (`ui/battery_indicator.slint`, `meshcadet-battery-glanceable-indicator`
/// campaign) renders a distinct shape/color per `battery-level` state (0
/// Unknown outline through 5 High fill). See that module's own doc for why
/// it is a separate, narrower component/render path — same shape as its
/// sibling `signal_meter`.
pub mod battery_indicator;

pub mod contact_list_portrait_promo;
/// Promotional landing-page screenshot render rig for the contact-list
/// screen (`site/index.html`'s screenshots gallery). See that module's own
/// doc for why it copies the real screen's markup in full rather than a
/// narrow single-mechanism proof.
pub mod contact_list_promo;

/// Promotional landing-page screenshot render rig for the message-view
/// screen. See `contact_list_promo`'s module doc for the shared rationale.
pub mod message_view_promo;

/// Host render rig for the PORTRAIT (Heltec 240x320) message-view
/// composition (`firmware/src/ui/screens/message_view_portrait.rs`) — the
/// per-board arrangement the T-Deck does not compile. Deliberately outside
/// the golden gate's `RIGS` (the committed T-Deck baseline must stay
/// untouched); bound to the firmware by `xtask verify-screen-markup-drift`,
/// with its own assertions in `tests/portrait_message_view.rs` and a
/// committed PNG under `docs/renders/portrait-screens/`.
pub mod message_view_portrait_promo;

/// Host render rig for the PORTRAIT PIN-entry pad
/// (`firmware/src/ui/screens/pin_entry_portrait.rs`). Same posture as
/// `message_view_portrait_promo`: outside the golden gate's `RIGS` (the
/// committed T-Deck baseline must stay untouched), bound to the firmware by
/// `xtask verify-screen-markup-drift`, asserted by
/// `tests/portrait_pin_entry.rs`, and rendered to
/// `docs/renders/portrait-screens/pin_entry.png`.
pub mod pin_entry_portrait_promo;

/// Host render rig for the PORTRAIT lock overlay
/// (`firmware/src/ui/screens/lock_portrait.rs`). Same posture as
/// `message_view_portrait_promo`: outside the golden gate's `RIGS`, bound to
/// the firmware by `xtask verify-screen-markup-drift`, asserted by
/// `tests/portrait_lock.rs`, and rendered to
/// `docs/renders/portrait-screens/lock.png`.
pub mod lock_portrait_promo;

/// Host render rig for the PORTRAIT GPS status screen
/// (`firmware/src/ui/screens/gps_status_portrait.rs`). Same posture as
/// `message_view_portrait_promo`: outside the golden gate's `RIGS`, bound to
/// the firmware by `xtask verify-screen-markup-drift`, asserted by
/// `tests/portrait_gps_status.rs`, and rendered to
/// `docs/renders/portrait-screens/gps_status.png`.
pub mod gps_status_portrait_promo;

/// Host render rig for the PORTRAIT admin menu
/// (`firmware/src/ui/screens/admin_menu_portrait.rs`, ADR-0018 D7's stacked
/// rows). Same posture as `message_view_portrait_promo`: outside the golden
/// gate's `RIGS`, bound to the firmware by
/// `xtask verify-screen-markup-drift`, asserted by
/// `tests/portrait_admin_menu.rs`, and rendered to
/// `docs/renders/portrait-screens/admin_menu.png`.
pub mod admin_menu_portrait_promo;

/// Host render rig for the PORTRAIT boot splash
/// (`firmware/src/ui/screens/splash_portrait.rs`, ADR-0018 D1). Same posture
/// as the other portrait rigs: outside the golden gate's `RIGS`, bound to the
/// firmware by `xtask verify-screen-markup-drift`, asserted by
/// `tests/portrait_splash.rs`, and rendered to
/// `docs/renders/portrait-screens/splash.png`.
pub mod splash_portrait_promo;

/// Host render rig for the PORTRAIT unprovisioned screen
/// (`firmware/src/ui/screens/unprovisioned_portrait.rs`, ADR-0018 D1). Same
/// posture as the other portrait rigs — and the only full-markup rig this
/// screen has, since the landscape module is deliberately not mirrored by
/// `ui_sim`'s `HostSimUi` (see `xtask`'s `NO_FULL_COPY_RIG` reason).
pub mod unprovisioned_portrait_promo;

/// Promotional landing-page screenshot render rig for the compose screen.
/// See `contact_list_promo`'s module doc for the shared rationale.
pub mod compose_promo;

/// Host render rig for the Heltec V4's compose screen **with its on-screen
/// keyboard** (`firmware/src/ui/screens/compose_heltec.rs` +
/// `firmware/src/ui/osk.slint`) — the per-board composition the T-Deck does
/// not compile. Deliberately outside the golden gate's `RIGS` (the committed
/// T-Deck baseline must stay untouched); bound to the firmware by
/// `xtask verify-screen-markup-drift`, with its own assertions in
/// `tests/compose_heltec_osk.rs` (layout/editing) and
/// `tests/compose_heltec_go.rs` (the GO send affordance and its sequencing),
/// plus a committed PNG under `docs/renders/`.
/// See that module's own doc for the gating and the pixel arithmetic.
pub mod compose_heltec_promo;

/// Promotional landing-page screenshot render rig for the boot splash
/// screen. See `contact_list_promo`'s module doc for the shared rationale.
pub mod splash_promo;

/// Host-native regression guard for `meshcadet-boot-splash-renders-no-
/// component-set` — isolates the `backdrop_asset.rs::shared_backdrop_image()`
/// component-steal mechanism that silently dropped every boot-splash
/// render, independent of the full splash markup (already covered by
/// `splash_promo`'s own test). See that module's own doc for the full
/// root-cause writeup.
pub mod splash_backdrop_steal_probe;

/// Host-sim render rig — proves `protocol::emoji::normalize_inbound`
/// actually closes the "blank cell" defect on a REAL Slint render, not just
/// in `protocol`'s own host unit tests. See that module's own doc for the
/// hand-built minimal `BitmapFont` this rig registers and why.
pub mod emoji_blank_cell_probe;

/// Golden-framebuffer gate over every gated render rig. See its own module
/// doc; the integration test lives in `tests/golden_framebuffers.rs`.
pub mod golden;

/// Host-sim render rig for `EmojiPickerGrid` (the shared
/// `firmware/src/ui/emoji_picker.slint`, which `compose.rs` mounts) — proves
/// the 96-entry/6-category-tab picker's touch reachability on a REAL Slint
/// render (`meshcadet-emoji-picker-expansion`). See that module's own doc
/// for why it's a narrower single-mechanism rig, not the full-screen
/// `compose_promo` mirror (which never opens the picker overlay).
pub mod compose_picker_probe;

/// Host-sim render rig proving fixed-UI-emoji per-site colorization
/// (`meshcadet-emoji-mono-glyph-legibility` Scope item 4) actually
/// composites: a hand-built minimal `BitmapFont` rendered through three
/// `Text` elements, one per colorized call site, each carrying that site's
/// real `Theme` color. See that module's own doc for the full mechanism.
pub mod emoji_color_probe;

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";

    export component HostSimUi inherits Window {
        width: 320px;
        height: 240px;
        background: Theme.space-deep;

        // FALLBACK path: fed at runtime from the build.rs-generated RGB565
        // byte array (see fallback_image.rs / lib.rs::render_host_sim_frame).
        in property <image> fallback_mascot;

        // PRIMARY path: @image-url + SLINT_EMBED_RESOURCES=embed-for-
        // software-renderer — identical mechanism to unprovisioned.rs.
        Image {
            source: @image-url("../../firmware/assets/space/starfield.png");
            x: 0px;
            y: 0px;
            width: 320px;
            height: 40px;
        }
        Image {
            source: @image-url("../../firmware/assets/space/planet_corner.png");
            x: 320px - 40px - 8px;
            y: 8px;
            width: 40px;
            height: 40px;
        }

        // FALLBACK path render target, standing in for the mascot position.
        Image {
            source: fallback_mascot;
            x: 320px / 2 - 12px;
            y: 100px;
            width: 24px;
            height: 24px;
        }
    }
}

struct HostSimPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for HostSimPlatform {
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

/// Unpack the build.rs-generated packed-RGB565 fallback array into a
/// `SharedPixelBuffer<Rgb8Pixel>` — the runtime half of the FALLBACK path
/// ("fed to Image::from_rgb8 / SharedPixelBuffer at runtime", per the
/// design plan).
fn fallback_image_rgb8() -> SharedPixelBuffer<Rgb8Pixel> {
    let w = fallback_image::FALLBACK_WIDTH as u32;
    let h = fallback_image::FALLBACK_HEIGHT as u32;
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(w, h);
    let bytes = buf.make_mut_bytes();
    for (i, word) in fallback_image::FALLBACK_RGB565.iter().enumerate() {
        let r5 = (word >> 11) & 0x1F;
        let g6 = (word >> 5) & 0x3F;
        let b5 = word & 0x1F;
        // Expand 5/6/5-bit channels back to 8-bit (matches the inverse of
        // ui/theme.rs::rgb565's truncating pack).
        let r8 = ((r5 << 3) | (r5 >> 2)) as u8;
        let g8 = ((g6 << 2) | (g6 >> 4)) as u8;
        let b8 = ((b5 << 3) | (b5 >> 2)) as u8;
        bytes[i * 3] = r8;
        bytes[i * 3 + 1] = g8;
        bytes[i * 3 + 2] = b8;
    }
    buf
}

/// One fully-rendered host-sim frame: `WIDTH * HEIGHT` RGB565 pixels,
/// row-major. Exercises BOTH the primary (`@image-url`) and fallback
/// (build.rs byte array) embed paths in a single component instance.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process (Slint
/// enforces a process-wide singleton) — callers must ensure this runs at
/// most once per process (see module doc: the `cargo test` harness calls
/// this from exactly one `#[test]`).
pub fn render_host_sim_frame() -> Vec<Rgb565Pixel> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
    slint::platform::set_platform(Box::new(HostSimPlatform {
        window: window.clone(),
        start: Instant::now(),
    }))
    .expect("Slint platform already set in this process");
    // Host-independence: every gated ui_sim rig renders with the REAL
    // on-device MeshCadetEmoji bitmap font, so no rig depends on the build
    // host's fontconfig / SLINT_EMBED_TEXTURES bake. See
    // `build.rs::lint_font_provisioning`.
    register_device_font(&window);

    let ui = HostSimUi::new().expect("HostSimUi::new");
    ui.set_fallback_mascot(Image::from_rgb8(fallback_image_rgb8()));
    ui.show().expect("HostSimUi::show");

    slint::platform::update_timers_and_animations();
    window.request_redraw();

    let mut framebuffer = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
    let rendered = window.draw_if_needed(|renderer| {
        renderer.render(&mut framebuffer, WIDTH as usize);
    });
    assert!(
        rendered,
        "host-sim frame was not dirty on first render — nothing painted"
    );

    framebuffer
}

/// Convert a rendered RGB565 framebuffer to an `image::RgbImage` (RGB8) for
/// PNG export — the host-sim render deliverable.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb_at(fb: &[Rgb565Pixel], x: u32, y: u32) -> (u8, u8, u8) {
        let px = fb[(y * WIDTH + x) as usize];
        let r5 = (px.0 >> 11) & 0x1F;
        let g6 = (px.0 >> 5) & 0x3F;
        let b5 = px.0 & 0x1F;
        (
            ((r5 << 3) | (r5 >> 2)) as u8,
            ((g6 << 2) | (g6 >> 4)) as u8,
            ((b5 << 3) | (b5 >> 2)) as u8,
        )
    }

    /// RGB565 is lossy (5/6/5 bits per channel): round an 8-bit-per-channel
    /// hex color through the SAME pack/expand path the renderer itself uses
    /// so expected-value comparisons below match what actually lands in the
    /// framebuffer, not the pre-quantization hex literal.
    fn quantize565(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
        let r5 = r >> 3;
        let g6 = g >> 2;
        let b5 = b >> 3;
        (
            ((r5 << 3) | (r5 >> 2)),
            ((g6 << 2) | (g6 >> 4)),
            ((b5 << 3) | (b5 >> 2)),
        )
    }

    /// Single test (see module doc + `render_host_sim_frame`'s panic note):
    /// Slint enforces one platform per process, and `cargo test` runs
    /// `#[test]` functions as threads in ONE process, so exactly one test
    /// function may call the render pipeline.
    #[test]
    fn host_sim_frame_exercises_both_embed_paths_and_paints_pixels() {
        let fb = render_host_sim_frame();
        assert_eq!(fb.len(), (WIDTH * HEIGHT) as usize);

        let space_deep = quantize565(0x07, 0x0a, 0x12);

        // Background (space-deep) must be visible somewhere the images
        // don't cover, e.g. bottom-left corner.
        let bg = rgb_at(&fb, 4, HEIGHT - 4);
        assert_eq!(
            bg,
            space_deep,
            "space-deep background did not render at (4, {})",
            HEIGHT - 4
        );

        // PRIMARY path #1 — starfield header strip must contain at least one
        // non-background (star) pixel: proves the @image-url PNG actually
        // decoded and painted, not just "compiled to a blank/placeholder".
        let starfield_has_content =
            (0..320u32).any(|x| (0..40u32).any(|y| rgb_at(&fb, x, y) != space_deep));
        assert!(
            starfield_has_content,
            "starfield.png region is entirely blank/background"
        );

        // PRIMARY path #2 — corner planet region must contain its
        // planet-warm body color somewhere near its center.
        let planet_center = rgb_at(&fb, 320 - 40 - 8 + 20, 8 + 20);
        assert_ne!(
            planet_center, space_deep,
            "planet_corner.png did not paint over the backdrop"
        );

        // FALLBACK path — the build.rs-generated moon-silver swatch must be
        // visible at its known center (proves SharedPixelBuffer::from_rgb8
        // fed from a build-time byte array actually renders).
        let fallback_center = rgb_at(&fb, WIDTH / 2, 112);
        assert_eq!(
            fallback_center,
            quantize565(0xc8, 0xd0, 0xe0),
            "fallback moon-silver swatch (build.rs byte-array path) did not render at its expected center"
        );
    }
}
