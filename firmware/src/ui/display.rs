// SPDX-License-Identifier: GPL-3.0-only
//! T-Deck Plus display driver wrapper.
//!
//! Wraps `mipidsi::Display` (ST7789 profile) on the SPI2 bus with the T-Deck
//! Plus display pin assignments.
//!
//! # Pin assignments
//!
//! The panel's wiring is a **board fact** and lives in the T-Deck Plus claim
//! table in `firmware_core::board`; `crate::board_pins` binds it to hardware.
//! Every pin below reaches this module as a constructed driver, never as a
//! number — the table is the single source of truth (ADR-0016 D3 slice (c)).
//!
//! | Signal | Role              | Notes |
//! |--------|-------------------|-------|
//! | SCK    | `Role::RadioSck`  | Shared SPI2 (also radio) |
//! | MOSI   | `Role::RadioMosi` | Shared SPI2 |
//! | MISO   | `Role::RadioMiso` | Shared SPI2 |
//! | CS     | `Role::LcdCs`     | LCD chip-select (radio CS separate) |
//! | DC     | `Role::LcdDc`     | Data/Command |
//! | RST    | `Role::LcdRst`    | Display reset (radio RST separate) |
//! | BL     | `Role::LcdBacklight` | Backlight PWM (LEDC ch1/tim1, 2 kHz, full duty = on) |
//!
//! # Display geometry
//!
//! The T-Deck Plus 2.8" ST7789V2 is configured in landscape mode:
//! - Width  = 320 px  (post-rotation logical frame, used for line buffers + Slint size)
//! - Height = 240 px
//!
//! The ST7789 native (un-rotated) framebuffer is portrait 240 × 320.
//! `mipidsi::Builder::display_size()` takes the **native** dimensions; the Deg90
//! rotation flag in MADCTL swaps rows/columns so the logical drawing surface
//! becomes 320 × 240 landscape.
//!
//! # Slint integration
//!
//! `TDeckDisplay` implements the `LineFlush` trait used by the Slint
//! `SoftwareRenderer`.  The renderer calls `flush_line_range()` for each dirty
//! horizontal strip; this function sets the display window to that strip and
//! writes the RGB565 pixel data via SPI. Rendering line-by-line rather than
//! into a full frame buffer saves ~149 KB of RAM at the cost of multiple SPI
//! writes per refresh cycle — the SPI bus runs at 40 MHz, so a 320-pixel
//! RGB565 line (640 bytes) is ~128 µs of pure data transfer, issued as 10
//! chunked 64-byte writes (≤ 12.8 µs each) by `display-interface-spi`'s
//! internal buffering (see `docs/perf/spi2-arbitration-r1.md` §Q5 — the
//! bus is released and re-arbitrated after each 64-byte chunk, not once
//! per line).
//!
//! # Flush window: `set_pixels`, not `fill_contiguous` (ADR-0018 D5)
//!
//! `flush_line_range` addresses each dirty strip through
//! `mipidsi::Display::set_pixels` rather than `DrawTarget::fill_contiguous`.
//! The reason is the runtime-rotation trap, not a preference:
//! `Display::set_orientation` updates the driver's own MADCTL copy and writes
//! the command, and nothing else, so `OriginDimensions::size()` and
//! `orientation()` keep returning their BUILD-TIME values
//! (`mipidsi-0.8.0/src/lib.rs:159-180`, `graphics.rs:123-126`).
//! `fill_contiguous` intersects the requested area with that stale box
//! (`graphics.rs:49-72`), so once the logical frame changes at runtime it
//! clips silently — measured on the stale `Deg90` box: portrait→landscape
//! drops the right 80 columns, landscape→portrait sends nothing at all for
//! the rows past 240. `set_pixels` (`lib.rs:225-240`) sets the address window
//! and streams the pixels with no clipping whatsoever.
//!
//! The trade is explicit: `set_pixels` performs **no bounds checking**, so the
//! window is the only thing keeping a flush inside the frame. That window is
//! computed by [`firmware_core::ui::flush_window::line_window`] from the
//! active frame (host-tested in `firmware-core`, edges and off-by-ones
//! included). Every call below also *states* the invariant in a
//! `debug_assert!`, but that assertion is documentation rather than
//! enforcement: `firmware/Cargo.toml` sets `debug-assertions = false` in
//! `[profile.dev]` (the size constraint documented there) and release does not
//! enable them, so it fires in no firmware build. The exhaustive host test in
//! `firmware-core` is what actually enforces the property, and an out-of-frame
//! window in shipped firmware would still be written — which is why the
//! derivation and that test carry the weight, not the assertion.
//!
//! The offset dependency: `set_address_window` (`lib.rs:298-316`) adds
//! `ModelOptions::display_offset`, adjusted for the rotation's mirror/reverse
//! bits and then swapped for a vertical rotation. That whole expression
//! collapses to exactly `(0, 0)` here — both panels declare
//! `display_offset = (0, 0)` (`firmware_core::board`) and `.display_size()` is
//! the native geometry, so the mirror term
//! `FRAMEBUFFER_SIZE - (display_size + offset)` is zero as well. The logical
//! coordinates this file hands `set_pixels` are therefore the coordinates the
//! controller receives. That is a hard dependency, pinned by the `const`
//! assert next to the backlight one below rather than left as a comment: a
//! panel with a non-zero offset would translate the window out from under the
//! frame this file validates against.

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use mipidsi::Builder;
use mipidsi::dcs;
use mipidsi::models::ST7789;
use mipidsi::options::{ColorInversion, ColorOrder, Orientation, Rotation};

use esp_idf_hal::{
    delay::FreeRtos,
    gpio::{Output, OutputPin, PinDriver},
    ledc::{LedcChannel, LedcTimerDriver},
    spi::{SpiDeviceDriver, SpiDriver},
};
// Driver gating: `LedcDriver` is the T-Deck's PWM backlight handle; the Heltec's backlight
// is a plain `PinDriver` (digital on/off), so the import is T-Deck-only — the
// same board split the two display drivers themselves carry.
#[cfg(not(feature = "board-heltec-v4"))]
use esp_idf_hal::ledc::LedcDriver;

use crate::board_pins::BOARD;
use firmware_core::board::{
    PanelBacklightMode, PanelColorOrder, PanelInversion, PanelProfile, PanelRotation,
    HELTEC_V4_TFT_KIT_PANEL,
};
use firmware_core::ui::flush_window::{full_frame_line_windows, line_window};

/// The panel facts for the selected board, read from `firmware_core::board`'s
/// table rather than restated here. A bare-OLED panel has no ST7789 profile and
/// cannot build this driver.
pub const PANEL: &PanelProfile = match BOARD.panel_profile() {
    Some(panel) => panel,
    None => panic!("the selected board has no ST7789 panel profile"),
};

/// The active logical (post-rotation) frame a flush window is derived from and
/// validated against.
///
/// Both shipped panels boot at `Deg90` over a 240x320 native panel, i.e.
/// 320x240, and the T-Deck keeps that frame forever. The Heltec switches to
/// portrait (240x320) at boot and back to landscape for Compose, so the flush
/// path reads the frame from the display wrapper's `frame_size` field — set by
/// [`TDeckDisplay::set_rotation`]/[`HeltecDisplay::set_rotation`] — rather than
/// this boot-time default. This constant remains the value the constructor
/// starts from and the width the line buffer is sized for (the widest frame).
const BOOT_FRAME_SIZE: (u16, u16) = PANEL.logical_size();

/// The logical frame a given rotation produces from [`PANEL`]'s native
/// geometry.
const fn logical_size_for_rotation(rotation: PanelRotation) -> (u16, u16) {
    if rotation.swaps_axes() {
        (PANEL.native_height, PANEL.native_width)
    } else {
        (PANEL.native_width, PANEL.native_height)
    }
}

/// Display width in pixels (boot frame, post-rotation logical). This is the
/// WIDEST frame either panel can produce, so the line buffer is sized from it
/// even after a portrait switch.
pub const DISPLAY_WIDTH: u32 = BOOT_FRAME_SIZE.0 as u32;
/// Display height in pixels (boot frame, post-rotation logical).
pub const DISPLAY_HEIGHT: u32 = BOOT_FRAME_SIZE.1 as u32;
/// Panel SPI clock, from the board profile (40 MHz on both shipped panels).
pub const DISPLAY_BAUD_HZ: u32 = PANEL.spi_baud_hz;

// The driver wrapper and the profile must agree about how the backlight is
// driven; a mismatch is a build failure, not a panel that stays dark (or a
// boost converter driven with DC).
#[cfg(not(feature = "board-heltec-v4"))]
const _: () = assert!(
    matches!(PANEL.backlight, PanelBacklightMode::Pwm),
    "TDeckDisplay requires a PWM backlight profile"
);

// The flush path hands `Display::set_pixels` logical (post-rotation) frame
// coordinates, and `set_address_window` adds the panel's `display_offset` —
// after its mirror/reverse adjustment and, for a vertical rotation, the axis
// swap — with no clipping afterwards. With `display_offset = (0, 0)` that
// expression is exactly (0, 0): the mirror term is
// `FRAMEBUFFER_SIZE - (display_size + offset)`, and `.display_size()` here is
// the native geometry (see the module doc's offset paragraph). A non-zero
// offset would shift the window out from under the frame `flush_line`'s
// `debug_assert!` checks, so a panel that needs one is a BUILD failure rather
// than a review note.
const _: () = assert!(
    PANEL.offset_x == 0 && PANEL.offset_y == 0,
    "the set_pixels flush path assumes display_offset == (0, 0) on every panel"
);

const fn mipidsi_rotation(rotation: PanelRotation) -> Rotation {
    match rotation {
        PanelRotation::Deg0 => Rotation::Deg0,
        PanelRotation::Deg90 => Rotation::Deg90,
        PanelRotation::Deg180 => Rotation::Deg180,
        PanelRotation::Deg270 => Rotation::Deg270,
    }
}

const fn mipidsi_orientation(rotation: PanelRotation) -> Orientation {
    Orientation::new().rotate(mipidsi_rotation(rotation))
}

pub(crate) const fn mipidsi_color_order(order: PanelColorOrder) -> ColorOrder {
    match order {
        PanelColorOrder::Rgb => ColorOrder::Rgb,
        PanelColorOrder::Bgr => ColorOrder::Bgr,
    }
}

pub(crate) const fn mipidsi_inversion(inversion: PanelInversion) -> ColorInversion {
    match inversion {
        PanelInversion::Normal => ColorInversion::Normal,
        PanelInversion::Inverted => ColorInversion::Inverted,
    }
}

/// Alias for the concrete mipidsi display type both board drivers wrap.
///
/// `SpiDeviceDriver<'d, &'d SpiDriver<'d>>` wraps the board's LCD SPI device
/// (the shared SPI2 bus on the T-Deck; the write-only SPI3 bus on the Heltec)
/// and its CS pin.
pub type BoardDisplayInner<'d> = mipidsi::Display<
    display_interface_spi::SPIInterface<SpiDeviceDriver<'d, &'d SpiDriver<'d>>, PinDriver<'d, Output>>,
    ST7789,
    PinDriver<'d, Output>,
>;

// ── Shared flush path ───────────────────────────────────────────────────────

/// Address one dirty horizontal strip through `Display::set_pixels`.
///
/// Shared by [`TDeckDisplay::flush_line_range`] and
/// [`HeltecDisplay::flush_line_range`], so the window arithmetic and the frame
/// check exist exactly once for both boards — see the module doc's "Flush
/// window" section for why it is `set_pixels` rather than `fill_contiguous`,
/// and what the `display_offset == (0, 0)` dependency is.
///
/// `line_y`/`x_start` identify the strip; `pixels`' own `len()` is its width
/// (see [`TDeckDisplay::flush_line_range`]'s "Zero-alloc flush path").
fn flush_line(
    display: &mut BoardDisplayInner<'_>,
    frame_size: (u16, u16),
    line_y: u16,
    x_start: u16,
    pixels: impl ExactSizeIterator<Item = Rgb565>,
) -> anyhow::Result<()> {
    let len = pixels.len();
    // `set_pixels` does no bounds checking, so a length that does not fit its
    // `u16` window must be refused, never truncated: a truncated length would
    // stream the wrong number of pixels into a window this function still
    // believes is correct. Unreachable in practice (`platform.rs`'s line
    // buffer is `DISPLAY_WIDTH` wide), and one comparison on a path that is
    // about to do SPI work regardless.
    let Ok(len) = u16::try_from(len) else {
        return Err(anyhow::anyhow!(
            "flush_line_range: dirty span {len} px does not fit a u16 window"
        ));
    };
    // `None` = nothing to address (an empty span): the same no-op the previous
    // `fill_contiguous` path took, where an empty area's intersection with the
    // bounding box had no `bottom_right` and the driver wrote nothing.
    let Some(window) = line_window(frame_size, line_y, x_start, len) else {
        return Ok(());
    };
    // The failure mode `set_pixels` introduces is exactly the one this
    // assertion names: no clipping, so an out-of-frame window is written as
    // given. No firmware profile evaluates this `debug_assert!`
    // (`debug-assertions = false` in both `[profile.dev]` and release), so it
    // is documentation, not a guard. `firmware_core::ui::flush_window`'s
    // exhaustive host test over `line_window`/`is_in_frame` is the enforcement
    // (ADR-0018 D5); an out-of-frame window reaching this point in shipped
    // firmware would still be written.
    debug_assert!(
        window.is_in_frame(frame_size.0, frame_size.1),
        "flush_line_range: window {window:?} is outside the {}x{} active frame \
         (line {line_y}, x {x_start}, len {len}) — set_pixels does not clip, \
         so this would address pixels outside the frame",
        frame_size.0,
        frame_size.1,
    );
    display
        .set_pixels(window.sx, window.sy, window.ex, window.ey, pixels)
        .map_err(|e| anyhow::anyhow!("flush_line_range failed: {:?}", e))
}

/// Display driver wrapper with backlight control.
///
/// Driver gating: T-Deck-only, and gated at the ITEM level rather than by splitting the
/// module, because `display.rs` is genuinely shared: [`PANEL`], [`flush_line`]
/// (the one `set_pixels` window computation both boards use), the mipidsi
/// option mappers and [`BoardDisplayInner`] are board-agnostic. Gating this
/// struct and its `impl` is what makes the Heltec build stop compiling — and
/// warning about — the T-Deck driver.
#[cfg(not(feature = "board-heltec-v4"))]
pub struct TDeckDisplay<'d> {
    inner: BoardDisplayInner<'d>,
    backlight: LedcDriver<'d>,
    /// Active logical frame — the boot frame on this board and, by policy,
    /// never anything else (see `TDeckDisplay::set_rotation`).
    frame_size: (u16, u16),
}

#[cfg(not(feature = "board-heltec-v4"))]
impl<'d> TDeckDisplay<'d> {
    /// Initialise the ST7789 display.
    ///
    /// `spi_device`: SPI device driver for the LCD chip-select
    /// (`Role::LcdCs`).
    /// `dc`: Data/Command pin (`Role::LcdDc`).
    /// `rst`: Display reset pin (`Role::LcdRst`).
    /// `backlight_channel`: LEDC channel peripheral.
    /// `backlight_timer`: Pre-configured LEDC timer driver (2 kHz, 10-bit).
    /// `backlight_pin`: `Role::LcdBacklight`, consumed by the LEDC driver.
    ///
    /// # Backlight drive method
    ///
    /// The T-Deck Plus backlight boost converter requires a PWM switching signal
    /// on `Role::LcdBacklight` — a static GPIO `set_high()` does NOT activate it.
    /// This function drives that pin via the LEDC peripheral at 100% duty cycle
    /// (full brightness). The `LedcDriver` is stored for program lifetime so the
    /// PWM signal is never interrupted.
    ///
    /// # Ordering: controller init + clear BEFORE backlight-on
    ///
    /// BUG FIX: the backlight used to come on
    /// (full duty) BEFORE the ST7789 controller's own init sequence ran.  The
    /// ST7789's frame memory (GRAM) is not guaranteed to be cleared by the
    /// RESX hardware-reset pulse `Builder::init` issues below — on a warm
    /// reboot (no full power-loss) it can still hold whatever the PREVIOUS
    /// firmware session last drew (e.g. the contact list). With the backlight
    /// already lit at that point, that leftover frame was briefly visible on
    /// the panel before the first real frame (the boot splash) was ever
    /// flushed over SPI — the "app screen flashes before the splash" defect.
    /// Fixing this in `screens::splash`/`UiRuntime` alone can't help: the
    /// leak happens here, before either of those even runs. The fix: bring
    /// the backlight up at ZERO duty, run the controller's init sequence,
    /// explicitly clear the whole panel to black, and ONLY THEN raise the
    /// backlight to full duty — so the first pixels the backlight ever
    /// illuminates are black, never a stale previous-session frame.
    ///
    /// # Errors
    ///
    /// Returns an error if the LEDC or mipidsi init sequence fails.
    pub fn new<C: LedcChannel + 'd>(
        spi_device: SpiDeviceDriver<'d, &'d SpiDriver<'d>>,
        dc: PinDriver<'d, Output>,
        rst: PinDriver<'d, Output>,
        backlight_channel: C,
        backlight_timer: LedcTimerDriver<'d, C::SpeedMode>,
        backlight_pin: impl OutputPin + 'd,
    ) -> anyhow::Result<Self> {
        // Bring up the LEDC channel but hold it at ZERO duty (backlight OFF)
        // until the panel's GRAM has been cleared below — see "Ordering"
        // above. A plain GPIO set_high() would be insufficient regardless:
        // the T-Deck Plus panel uses a boost converter on `Role::LcdBacklight`
        // that needs a PWM switching input, not DC.
        let mut backlight = LedcDriver::new(backlight_channel, backlight_timer, backlight_pin)
            .map_err(|e| anyhow::anyhow!("backlight LEDC init failed: {:?}", e))?;
        backlight
            .set_duty(0)
            .map_err(|e| anyhow::anyhow!("backlight set_duty failed: {:?}", e))?;

        let di = display_interface_spi::SPIInterface::new(spi_device, dc);
        let mut display = Builder::new(ST7789, di)
            // BUG FIX: mipidsi 0.8 display_size() takes the NATIVE (un-rotated) framebuffer
            // dimensions.  ST7789::FRAMEBUFFER_SIZE = (240, 320) (portrait).
            // Passing (320, 240) triggered: assert!(320 + 0 <= 240) → panic.
            // With (240, 320) the assertion passes and the Deg90 MADCTL flag below
            // produces the 320×240 landscape logical surface (options::display_size()
            // swaps width/height for vertical rotations).
            .display_size(PANEL.native_width, PANEL.native_height)
            .orientation(mipidsi_orientation(PANEL.rotation))
            // Panel facts come from the board table. The T-Deck profile's
            // values are the ones this driver shipped before the move
            // (Rgb + Inverted + Deg90). The Heltec profile is Rgb + Inverted +
            // Deg90 too — the same setting, but measured separately on the
            // owner's V4.3 panel (see that profile's doc for the chain).
            .display_offset(PANEL.offset_x, PANEL.offset_y)
            // BUG FIX: the T-Deck
            // Plus ST7789V2 panel is wired RGB, not BGR — `ColorOrder::Rgb`
            // is the correct setting. An earlier fix set this to `ColorOrder::Bgr` to cure
            // an accent-blue-renders-orange symptom, but that panel was, at
            // the time, ALSO missing `.invert_colors(...)` (see below): with
            // inversion absent, a correctly-ordered #00b4ff cyan already
            // rendered as its photometric complement (~#ff4b00, orange) —
            // the true bug was the missing inversion, not channel order.
            // Swapping to BGR on top of that masked the inversion bug for
            // that one hue by compounding two errors (swap the channels,
            // THEN complement them): (0,180,255) → swap → (255,180,0) →
            // complement → (0,75,255), which reads as a plausible blue.
            // Once `ColorInversion::Inverted` was added in a later fix,
            // that compounding
            // stopped cancelling out and the raw channel swap became visible
            // on its own: cyan (0,180,255) swapped to (255,180,0) = amber/
            // yellow, and the cool grey #a0a8b0 (160,168,176) swapped to
            // (176,168,160), a warm/brown grey — exactly the symptom this
            // fix addresses. With `ColorOrder::Rgb` restored and inversion
            // already correct, both render as intended (cyan stays cyan,
            // the grey stays cool). `ColorOrder` only controls the MADCTL
            // subpixel-order bit sent to the controller here — it does not
            // touch how embedded_graphics decodes an RGB565 word into R/G/B
            // components — so this is the single point of truth; the
            // RGB565 unpack in `ui/platform.rs::process_line`
            // (r=bits15-11, g=bits10-5, b=bits4-0 → `Rgb565::new(r,g,b)`) is
            // a standard, unswapped decode with no compensating swap.
            .color_order(mipidsi_color_order(PANEL.color_order))
            // BUG FIX: the T-Deck
            // Plus 2.8" panel is an IPS ST7789V2 that requires the controller's
            // INVON (invert-mode-on) command to render true colors — without
            // it the panel shows the photometric inverse of every pixel this
            // driver pushes: a #0d1117 near-black background renders near-white,
            // and saturated accents render as their RGB-complement (e.g. cyan
            // as orange). mipidsi's `ColorInversion` default is `Normal`, which
            // sends INVOFF during `Builder::init` (see
            // `models::st7789::init` → `SetInvertMode`) — leaving this unset
            // silently picks the wrong polarity for this panel. This also
            // retroactively explains the earlier "white-on-white splash logo"
            // defect: a black-on-black framebuffer was displayed light by the
            // inverted panel.
            .invert_colors(mipidsi_inversion(PANEL.inversion))
            .reset_pin(rst)
            .init(&mut FreeRtos)
            .map_err(|e| anyhow::anyhow!("display init failed: {:?}", e))?;

        // Clear the whole panel to black — overwriting any leftover GRAM
        // contents from a previous session — BEFORE the backlight comes on
        // (see "Ordering" above).
        display
            .clear(Rgb565::BLACK)
            .map_err(|e| anyhow::anyhow!("display clear failed: {:?}", e))?;

        // Only now raise the backlight to full duty: every pixel it
        // illuminates from this point on is either black (this clear) or a
        // real Slint-rendered frame, never stale GRAM data.
        backlight
            .set_duty(backlight.get_max_duty())
            .map_err(|e| anyhow::anyhow!("backlight set_duty failed: {:?}", e))?;

        Ok(TDeckDisplay {
            inner: display,
            backlight,
            frame_size: BOOT_FRAME_SIZE,
        })
    }

    /// Maximum brightness percentage accepted by [`Self::set_brightness`]
    /// (100 = full duty).
    pub const BRIGHTNESS_MAX_PCT: u8 = 100;

    /// Set the backlight to `percent` (0..=100) of full duty via the LEDC
    /// PWM channel on `Role::LcdBacklight` (2 kHz, 10-bit timer — `main.rs`'s
    /// `bl_timer` construction). `percent` is clamped to `0..=100` defensively — a
    /// stray out-of-range value must not compute a duty above
    /// `get_max_duty()` or silently wrap.
    ///
    /// Integer-scales (`max_duty * percent / 100`) rather than going through
    /// floating point: `max_duty` is 10-bit (`<=1023`), so `max_duty *
    /// percent` fits comfortably in `u32` with no overflow, and this avoids
    /// any float<->duty rounding surprises on this target.
    ///
    /// meshcadet-power-optimization Phase 4: this is the mechanism the
    /// admin-menu brightness stepper (`RuntimeSettings::backlight_brightness`)
    /// drives; [`Self::set_backlight`] below is now a thin wrapper over it so
    /// every existing on/off call site is unaffected.
    ///
    /// # Errors
    ///
    /// Returns an error if the LEDC duty-cycle write fails.
    pub fn set_brightness(&mut self, percent: u8) -> anyhow::Result<()> {
        let percent = percent.min(Self::BRIGHTNESS_MAX_PCT) as u32;
        let max_duty = self.backlight.get_max_duty();
        let duty = max_duty * percent / 100;
        self.backlight
            .set_duty(duty)
            .map_err(|e| anyhow::anyhow!("backlight set_duty failed: {:?}", e))
    }

    /// Turn the backlight on (full duty) or off (zero duty) via
    /// [`Self::set_brightness`]. Thin wrapper — `set_backlight(true)` ==
    /// `set_brightness(100)`, `set_backlight(false)` == `set_brightness(0)` —
    /// so every existing call site keeps its exact prior on/off behavior
    /// regardless of the configured brightness setting.
    ///
    /// # Sleep depth
    ///
    /// This function ONLY changes the `Role::LcdBacklight` LEDC PWM duty cycle —
    /// it does not touch the ST7789 controller itself. **CORRECTED
    /// (meshcadet-power-optimization Phase 5):** this doc used to claim the
    /// Slint cooperative render loop "keeps ticking... so the panel is
    /// showing the correct pixels the instant the backlight comes back on,
    /// with no re-render latency." That was true only while
    /// `UiRuntime::step()`'s render section ran unconditionally; Phase 5
    /// deliberately skips it entirely while `screen_asleep` (see
    /// `firmware_core::ui::idle_tick::render_gate`), so the panel's GRAM is
    /// no longer guaranteed current the instant the backlight returns. Real
    /// panel sleep depth — and the one actual caller of this function that
    /// puts the WHOLE device to sleep — is [`Self::sleep`]/[`Self::wake`],
    /// paired with `UiRuntime::sleep_screen`'s call to both; see
    /// `wake_screen`'s doc for how correctness is restored on wake (a forced
    /// full repaint), not by this function.
    ///
    /// # Errors
    ///
    /// Returns an error if the LEDC duty-cycle write fails.
    pub fn set_backlight(&mut self, on: bool) -> anyhow::Result<()> {
        self.set_brightness(if on { Self::BRIGHTNESS_MAX_PCT } else { 0 })
    }

    /// Put the ST7789 controller itself into its documented low-power sleep
    /// state — `DISPOFF` (raw DCS 0x28) then `SLPIN` (`mipidsi::Display::
    /// sleep`, which bundles the datasheet-mandated 120ms settling delay
    /// before any other command may be sent) — meshcadet-power-optimization
    /// Phase 5.
    ///
    /// Does NOT touch the backlight: `UiRuntime::sleep_screen` is the sole
    /// caller and already turns the backlight off itself (before calling
    /// this, so nothing is ever visibly lit mid-transition); ordering the
    /// two is that caller's concern, not this driver's.
    ///
    /// `DISPOFF` is sent via the `unsafe` `Display::dcs()` escape hatch —
    /// mipidsi's safe API only exposes `sleep`/`wake` (`SLPIN`/`SLPOUT`), not
    /// `DISPOFF`/`DISPON`. See [`Self::wake`] for the caller obligation this
    /// imposes: no other command may reach `self.inner` between a `sleep()`
    /// and its matching `wake()` (the only other method here that touches
    /// it is `flush_line_range`, and the render-skip gate above means
    /// `UiRuntime::step()` never calls it while asleep).
    ///
    /// # Errors
    ///
    /// Returns an error if either DCS command fails to send.
    pub fn sleep(&mut self) -> anyhow::Result<()> {
        // SAFETY: DISPOFF is sent before SLPIN — the controller's DBI
        // interface is still fully awake at this point, `sleep()`'s own
        // 120ms settling delay hasn't started yet, so this ordering imposes
        // no additional constraint beyond the one documented above.
        unsafe {
            self.inner
                .dcs()
                .write_command(dcs::SetDisplayOff)
                .map_err(|e| anyhow::anyhow!("ST7789 DISPOFF failed: {:?}", e))?;
        }
        self.inner
            .sleep(&mut FreeRtos)
            .map_err(|e| anyhow::anyhow!("ST7789 SLPIN failed: {:?}", e))
    }

    /// Reverse [`Self::sleep`]: `SLPOUT` (`mipidsi::Display::wake`, same
    /// 120ms settling delay) then `DISPON`.
    ///
    /// Does NOT force a Slint repaint itself — `UiRuntime::wake_screen` owns
    /// that (`window.request_redraw()`), since the ST7789's GRAM contents
    /// are unknown-stale after any model update that arrived during the
    /// sleep window had its render skipped (`render_gate`).
    ///
    /// # Errors
    ///
    /// Returns an error if either DCS command fails to send.
    pub fn wake(&mut self) -> anyhow::Result<()> {
        self.inner
            .wake(&mut FreeRtos)
            .map_err(|e| anyhow::anyhow!("ST7789 SLPOUT failed: {:?}", e))?;
        // SAFETY: DISPON is sent only after SLPOUT's 120ms settling delay
        // has already elapsed (`Display::wake` blocks for it above) — the
        // controller is documented to require exactly that ordering before
        // accepting any other command.
        unsafe {
            self.inner
                .dcs()
                .write_command(dcs::SetDisplayOn)
                .map_err(|e| anyhow::anyhow!("ST7789 DISPON failed: {:?}", e))
        }
    }

    /// Flush a partial horizontal strip to the display.
    ///
    /// See the module doc's "Flush window" section for the three invariants
    /// this path depends on: `mipidsi` leaves `size()`/`orientation()` stale
    /// after `set_rotation`, the flush must therefore stay on `set_pixels`
    /// (never `fill_contiguous`), and the offset arithmetic is safe only
    /// because `display_offset == (0, 0)` (the `const` assert beside
    /// [`Self::new`]).
    ///
    /// `line_y`: Y coordinate of the line (0 = top).
    /// `x_start`: leftmost pixel column of `pixels` (0-based).
    /// `pixels`: RGB565 iterator, left to right; its own reported `len()` is
    ///           the dirty-strip width (`range.end - range.start` from
    ///           Slint's `process_line`) — see "Zero-alloc flush path" below
    ///           for why this is derived rather than passed separately.
    ///
    /// Called by the Slint `LineBufferProvider` implementation so that only the
    /// renderer's dirty x-range is sent over SPI, avoiding black-pixel corruption
    /// of the surrounding undirty content on partial redraws.
    ///
    /// # Zero-alloc flush path
    ///
    /// PRIOR DEFECT: the call site (`ui/platform.rs::process_line`) used to
    /// `.collect()` the converted RGB565 pixels into a heap `Vec` before
    /// calling this function with a `&[Rgb565]` slice — a fresh heap
    /// allocation (and matching deallocation) on EVERY dirty scanline,
    /// confirmed at up to 240 times per full-window repaint (now recorded as a
    /// landed fix in `docs/perf/ui-perf-baseline.md` §3.4). This runs nested
    /// inside
    /// `ui::step()` → `render_if_needed()`, once per main-task dispatcher-loop
    /// iteration — the SAME iteration whose wall-clock length determines how
    /// promptly the NEXT iteration's CAD attempt / RX poll runs (`main.rs`'s
    /// dispatcher loop: CAD+TX → RX poll → `ui.step()`, in that order). Every
    /// allocator round-trip cut from this hot path shortens that iteration.
    ///
    /// FIX: accept a plain pixel iterator instead of a slice. `mipidsi`'s
    /// pixel write (`fill_contiguous` then, now `Display::set_pixels`
    /// directly — ADR-0018 D5) takes `impl IntoIterator<Item = Rgb565>` and
    /// streams pixels straight to the SPI peripheral — it never needed a
    /// materialized buffer. Taking an iterator here lets
    /// `process_line` pass its `range.clone().map(..)` conversion straight
    /// through with no intermediate collection: same SPI window-set + pixel
    /// stream as before (identical wire bytes, identical pixels), zero heap
    /// traffic per line.
    ///
    /// `ExactSizeIterator` (not a separately-passed `len: usize`) is the
    /// bound deliberately: an earlier draft of this fix took `len` as its own
    /// parameter, decoupled from the iterator — a caller could pass a `len`
    /// that disagreed with the iterator's actual element count with nothing
    /// to catch it (the old `&[Rgb565]` slice made length and content
    /// inseparable by construction; a raw `Iterator` parameter would have
    /// silently reintroduced that gap). Deriving the width from `pixels.len()`
    /// keeps that same one-value invariant with the allocation removed — and
    /// after the `set_pixels` migration it is what sizes the address window,
    /// so the invariant matters even more: nothing downstream clips a mismatch
    /// back into range.
    pub fn flush_line_range(
        &mut self,
        line_y: u16,
        x_start: u16,
        pixels: impl ExactSizeIterator<Item = Rgb565>,
    ) -> anyhow::Result<()> {
        flush_line(&mut self.inner, self.frame_size, line_y, x_start, pixels)
    }

    /// Switch the panel's MADCTL rotation and the active logical frame.
    ///
    /// **The T-Deck has exactly one frame and must never be rotated at runtime.**
    /// This method exists so both display types share the plumbing API, but its
    /// contract here is fixed-frame: a request for any rotation other than the
    /// boot one is an error, and the orientation policy
    /// (`firmware_core::ui::orientation`) never produces one. The
    /// `debug_assert_eq!` below states the same contract but is documentation,
    /// not enforcement: it fires in no firmware profile. The `anyhow::bail!`
    /// immediately after it is the real refusal.
    ///
    /// # ADR-0018 D5 invariants this method must not break
    ///
    /// 1. `mipidsi::Display::set_orientation` updates only the driver's own
    ///    MADCTL copy and writes command 0x36. `OriginDimensions::size()` and
    ///    `orientation()` keep returning the BUILD-TIME values afterwards —
    ///    they are stale, not updated. Never derive the flush frame from them.
    /// 2. The flush path must use `set_pixels`, which applies no clipping.
    ///    `fill_contiguous` intersects with that stale box and silently drops
    ///    pixels after a switch. Do not change [`Self::flush_line_range`]
    ///    back to `fill_contiguous`.
    /// 3. The `set_pixels` window is in logical coordinates only because
    ///    `display_offset == (0, 0)`; the `const` assert beside [`Self::new`]
    ///    pins that. Do not weaken it to make a future panel build.
    pub fn set_rotation(&mut self, rotation: PanelRotation) -> anyhow::Result<()> {
        debug_assert_eq!(
            rotation, PANEL.rotation,
            "TDeckDisplay has one fixed landscape frame; set_rotation is a \
             programming error here"
        );
        if rotation != PANEL.rotation {
            anyhow::bail!(
                "TDeckDisplay is fixed at {:?}; refusing rotation to {:?}",
                PANEL.rotation,
                rotation
            );
        }
        // Same frame: update the wrapper's bookkeeping through the same
        // `set_orientation` API the Heltec uses. The policy path never reaches
        // here on this board at all; this branch exists so the plumbing API is
        // identical on both display types.
        self.inner
            .set_orientation(mipidsi_orientation(rotation))
            .map_err(|e| anyhow::anyhow!("display set_orientation failed: {:?}", e))?;
        self.frame_size = logical_size_for_rotation(rotation);
        Ok(())
    }
}

// ── Heltec V4 TFT-kit display (slice d1) ────────────────────────────────────

/// The Heltec kit's ST7789 on its own SPI3 bus (write-only, no MISO), with a
/// **digital** backlight on GPIO21.
///
/// The panel facts (240x320 native, `Deg90`, `Rgb`, `Inverted` inversion,
/// 40 MHz) come from [`PANEL`] / [`HELTEC_V4_TFT_KIT_PANEL`], not from
/// constants in this file.
///
/// The inversion is a measured fact whose first reading was misread. The probe
/// filled red/green/blue/white and the panel showed
/// cyan/magenta/yellow/black — an exact bitwise complement — but that probe
/// never called `.invert_colors(...)`, so it ran at mipidsi's default
/// `Normal` (INVOFF). Under INVOFF this panel renders complemented, therefore
/// it needs `Inverted` (INVON), which is the **same** setting the T-Deck uses.
/// [`HELTEC_V4_TFT_KIT_PANEL`] records the full chain; the driver-side history
/// of getting this wrong is the reason `heltec_probe::format_panel_wiring`
/// now prints `inversion=` alongside the wiring it drove.
///
/// The backlight is driven **digital on/off**. The probe only ever drove it
/// static HIGH; PWM dimming is unproven on this panel, so `set_brightness`
/// treats any non-zero percentage as on and zero as off. A later slice that
/// proves PWM can add an LEDC path without changing the UI call sites.
#[cfg(feature = "board-heltec-v4")]
pub struct HeltecDisplay<'d> {
    inner: BoardDisplayInner<'d>,
    backlight: PinDriver<'d, Output>,
    /// Active logical frame — starts at the profile's boot rotation and
    /// changes only through [`Self::set_rotation`] at a navigation boundary.
    frame_size: (u16, u16),
}

const _: () = assert!(
    matches!(
        HELTEC_V4_TFT_KIT_PANEL.backlight,
        PanelBacklightMode::Digital
    ),
    "HeltecDisplay requires a digital backlight profile"
);

#[cfg(feature = "board-heltec-v4")]
impl<'d> HeltecDisplay<'d> {
    /// Initialise the kit's ST7789 panel.
    ///
    /// `spi_device` is the SPI3 device (SCK 17 / MOSI 33 / CS 15, no MISO),
    /// `dc` = GPIO16, `rst` = GPIO18, `backlight_pin` = GPIO21.
    ///
    /// The LEDC channel/timer arguments exist only so this constructor has the
    /// same call shape as [`TDeckDisplay::new`] in `ui_task`; this panel does
    /// not use PWM. They are dropped unused.
    ///
    /// Sequence: configure the backlight LOW, run the controller init, clear
    /// GRAM to black, then drive the backlight HIGH. This mirrors the T-Deck
    /// ordering (never illuminate stale GRAM), with a digital level instead of
    /// a duty cycle.
    pub fn new<C: LedcChannel + 'd>(
        spi_device: SpiDeviceDriver<'d, &'d SpiDriver<'d>>,
        dc: PinDriver<'d, Output>,
        rst: PinDriver<'d, Output>,
        _backlight_channel: C,
        _backlight_timer: LedcTimerDriver<'d, C::SpeedMode>,
        backlight_pin: impl OutputPin + 'd,
    ) -> anyhow::Result<Self> {
        let mut backlight = PinDriver::output(backlight_pin)
            .map_err(|e| anyhow::anyhow!("backlight output init failed: {:?}", e))?;
        backlight
            .set_low()
            .map_err(|e| anyhow::anyhow!("backlight low failed: {:?}", e))?;

        let di = display_interface_spi::SPIInterface::new(spi_device, dc);
        let mut display = Builder::new(ST7789, di)
            .display_size(PANEL.native_width, PANEL.native_height)
            .orientation(mipidsi_orientation(PANEL.rotation))
            .display_offset(PANEL.offset_x, PANEL.offset_y)
            .color_order(mipidsi_color_order(PANEL.color_order))
            // MEASURED, not chosen: the probe drove this panel with INVOFF
            // (mipidsi's default) and every phase came back as its exact
            // bitwise complement, so the panel's own polarity is inverted and
            // it needs INVON. Same setting as the T-Deck, arrived at
            // independently — see `HELTEC_V4_TFT_KIT_PANEL`.
            .invert_colors(mipidsi_inversion(PANEL.inversion))
            .reset_pin(rst)
            .init(&mut FreeRtos)
            .map_err(|e| anyhow::anyhow!("display init failed: {:?}", e))?;

        display
            .clear(Rgb565::BLACK)
            .map_err(|e| anyhow::anyhow!("display clear failed: {:?}", e))?;

        backlight
            .set_high()
            .map_err(|e| anyhow::anyhow!("backlight high failed: {:?}", e))?;

        Ok(Self {
            inner: display,
            backlight,
            frame_size: BOOT_FRAME_SIZE,
        })
    }

    /// Maximum brightness percentage accepted by [`Self::set_brightness`].
    pub const BRIGHTNESS_MAX_PCT: u8 = 100;

    /// Digital backlight level: `0` = off, any non-zero value = on.
    ///
    /// PWM dimming is **untested** on this panel (the probe only proved a
    /// static HIGH lights it), so this deliberately does not synthesise a
    /// duty cycle. The percentage argument is kept so the UI's brightness
    /// setting has one call shape across boards.
    pub fn set_brightness(&mut self, percent: u8) -> anyhow::Result<()> {
        if percent.min(Self::BRIGHTNESS_MAX_PCT) == 0 {
            self.backlight
                .set_low()
                .map_err(|e| anyhow::anyhow!("backlight low failed: {:?}", e))
        } else {
            self.backlight
                .set_high()
                .map_err(|e| anyhow::anyhow!("backlight high failed: {:?}", e))
        }
    }

    /// Turn the digital backlight on (full) or off.
    pub fn set_backlight(&mut self, on: bool) -> anyhow::Result<()> {
        self.set_brightness(if on { Self::BRIGHTNESS_MAX_PCT } else { 0 })
    }

    /// Fill the whole panel's GRAM with black, once, while the controller is
    /// still awake.
    ///
    /// Called from `UiRuntime::sleep_screen`'s black-fill step
    /// (`firmware_core::ui::idle_tick::SleepStep::ClearToBlack`), between the
    /// backlight-off step and [`Self::sleep`]'s `DISPOFF`/`SLPIN` — so the
    /// fill itself is never visible. It exists because this kit's panel is
    /// wired **3-wire** (SCK/MOSI/CS, no MISO): `DISPOFF` cannot be read back
    /// or otherwise verified, so "the controller blanked its output" is an
    /// assumption, not an observed fact. With the GRAM already black, the
    /// first incoming-message blink's backlight "on" phase reveals black even
    /// if `DISPOFF` had no effect on this panel — never the stale UI frame
    /// that was on screen when sleep began.
    ///
    /// Deliberately NOT part of [`Self::sleep`] and deliberately absent from
    /// the T-Deck driver: the black-fill belongs to the Heltec's
    /// `sleep_sequence` only, and the T-Deck's sleep path must stay free of
    /// any extra GRAM/SPI traffic.
    ///
    /// # Window source: the ACTIVE frame, never `mipidsi`'s bounding box
    ///
    /// `mipidsi::DrawTarget::clear` fills `self.bounding_box()`, which is
    /// derived from `ModelOptions::orientation` — the BUILD-TIME value.
    /// `set_orientation` updates only the driver's MADCTL copy, so after the
    /// Heltec's boot switch to portrait that box is still `Deg90` landscape
    /// (320x240) and `clear()` addresses 320 columns on a 240-column panel
    /// (the stale-box trap ADR-0018 D5 avoids everywhere else). This fill
    /// therefore derives one window per scanline from [`Self::frame_size`],
    /// the same active-frame source [`Self::flush_line_range`] uses, and
    /// writes through `set_pixels` (which never clips). The geometry is the
    /// host-tested
    /// [`firmware_core::ui::flush_window::full_frame_line_windows`].
    ///
    /// # Errors
    ///
    /// Returns an error if the GRAM fill fails.
    pub fn clear_to_black(&mut self) -> anyhow::Result<()> {
        for window in full_frame_line_windows(self.frame_size) {
            self.inner
                .set_pixels(
                    window.sx,
                    window.sy,
                    window.ex,
                    window.ey,
                    core::iter::repeat(Rgb565::BLACK).take(window.pixel_count() as usize),
                )
                .map_err(|e| anyhow::anyhow!("ST7789 GRAM black-fill failed: {:?}", e))?;
        }
        Ok(())
    }

    /// Put the ST7789 into DISPOFF + SLPIN. Same controller sequence as
    /// [`TDeckDisplay::sleep`]; the caller owns the backlight ordering.
    pub fn sleep(&mut self) -> anyhow::Result<()> {
        // SAFETY: DISPOFF is sent before SLPIN, while the DBI interface is
        // still awake (same ordering argument as the T-Deck driver).
        unsafe {
            self.inner
                .dcs()
                .write_command(dcs::SetDisplayOff)
                .map_err(|e| anyhow::anyhow!("ST7789 DISPOFF failed: {:?}", e))?;
        }
        self.inner
            .sleep(&mut FreeRtos)
            .map_err(|e| anyhow::anyhow!("ST7789 SLPIN failed: {:?}", e))
    }

    /// Reverse [`Self::sleep`]: SLPOUT then DISPON.
    pub fn wake(&mut self) -> anyhow::Result<()> {
        self.inner
            .wake(&mut FreeRtos)
            .map_err(|e| anyhow::anyhow!("ST7789 SLPOUT failed: {:?}", e))?;
        // SAFETY: DISPON is sent after SLPOUT's 120 ms settling delay has
        // elapsed (`Display::wake` blocks for it above).
        unsafe {
            self.inner
                .dcs()
                .write_command(dcs::SetDisplayOn)
                .map_err(|e| anyhow::anyhow!("ST7789 DISPON failed: {:?}", e))
        }
    }

    /// Flush a partial horizontal strip to the panel. Identical window
    /// arithmetic to [`TDeckDisplay::flush_line_range`] — both delegate to
    /// `flush_line`, the one place the `set_pixels` window is computed and
    /// checked against the ACTIVE frame.
    pub fn flush_line_range(
        &mut self,
        line_y: u16,
        x_start: u16,
        pixels: impl ExactSizeIterator<Item = Rgb565>,
    ) -> anyhow::Result<()> {
        flush_line(&mut self.inner, self.frame_size, line_y, x_start, pixels)
    }

    /// Switch the panel's MADCTL rotation and the active logical frame.
    ///
    /// This is the Heltec's runtime-rotation entry point (ADR-0018 D1/D5):
    /// called at a navigation boundary with the incoming screen's frame, after
    /// the outgoing screen is torn down and before the incoming one paints.
    ///
    /// It uses `mipidsi::Display::set_orientation`, which writes only MADCTL.
    /// The three invariants are the same as
    /// [`TDeckDisplay::set_rotation`]'s doc: `size()`/`orientation()` stay
    /// stale, the flush path must remain `set_pixels`, and the offset
    /// arithmetic is valid only because `display_offset == (0, 0)`. The
    /// wrapper tracks the active frame itself, so the flush path never reads
    /// the driver's stale box.
    pub fn set_rotation(&mut self, rotation: PanelRotation) -> anyhow::Result<()> {
        self.inner
            .set_orientation(mipidsi_orientation(rotation))
            .map_err(|e| anyhow::anyhow!("display set_orientation failed: {:?}", e))?;
        self.frame_size = logical_size_for_rotation(rotation);
        Ok(())
    }
}

/// The display type selected by the single board feature.
#[cfg(feature = "board-heltec-v4")]
pub type BoardDisplay<'d> = HeltecDisplay<'d>;
#[cfg(not(feature = "board-heltec-v4"))]
pub type BoardDisplay<'d> = TDeckDisplay<'d>;
