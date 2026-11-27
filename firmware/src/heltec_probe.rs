// SPDX-License-Identifier: GPL-3.0-only
//! Heltec WiFi LoRa 32 V4 + touch-kit hardware probe — `--features heltec-probe` only.
//!
//! # SAFETY — read this before adding anything to this file
//!
//! This build runs on real hardware with the case **closed** and an external
//! FEM fitted. It exists to answer three questions from the serial log alone,
//! so it must be harmless by construction:
//!
//! 1. The LoRa radio (SX1262) is **never initialised** and no SX1262 command is
//!    ever issued: GPIO9-14 are not configured at all and the radio module is
//!    not even declared here. TX is therefore impossible in this build.
//! 2. GPIO2 (FEM CSD) and GPIO46 (the identify companion line) are driven LOW
//!    **before** the FEM LDO (GPIO7) is raised; GPIO2 is read only afterwards.
//! 3. GPIO46 and GPIO2 are left driven LOW for the whole run (FEM PA path
//!    disabled); nothing in this file ever enables the PA path.
//! 4. **GPIO5 is never configured** — on the V4.2 (GC1109) revision it is not
//!    the FEM line and on V4.3 (KCT8103L) its function is unverified. Reading
//!    it would be pointless as well. Do not add it.
//! 5. Vext (GPIO36) is **active LOW**: it is driven LOW only after every load
//!    pin (panel + touch) has been configured as a floating input first, so no
//!    pin fights a powered-but-uninitialised load.
//!
//! Do **not** add a radio call, a GPIO5 reference or a `FemMode::Pa22`/
//! `PaBoost28` path to this module. If a probe of the radio ever seems
//! necessary, stop and report instead of adding it here.
//!
//! # Why raw stdout, not the logger
//!
//! The ESP-IDF logger prepends a varying `I (<uptime>) target:` header, which
//! would defeat both `diff` and `grep '^probe: '` — the same reason
//! `board_diag` writes straight to the console. Every line is formatted by
//! [`firmware_core::heltec_probe`] (host-tested) and written through
//! [`crate::serial_console::lock_tx`], under the same logger lock the
//! production path installs, so nothing can interleave with it.
//!
//! # Structure
//!
//! Every stage is independent: a failure prints a `probe: <stage> FAILED ...`
//! line and the probe continues, because each stage's result is separately
//! useful. The only stages that can stop later ones are the ones they feed
//! (e.g. no touch controller on GPIO47/48 means the panel test is skipped).
//! The run ends with `probe: done` and then idles forever — it never reboots,
//! so the log stays on the owner's terminal.
//!
//! All pin numbers come from [`firmware_core::board`]'s Heltec V4 claim tables
//! (R2 TFT kit for the panel/touch wiring, R2 Bare for the OLED pins), never
//! from literals — the one exception, the FEM identify companion line, is the
//! named constant [`HELTEC_V4_FEM_IDENTIFY_AUX_GPIO`].

use std::io::Write as _;

use esp_idf_hal::delay::FreeRtos;
use esp_idf_hal::gpio::{AnyIOPin, InputOutput, Output, PinDriver, Pull};
use esp_idf_hal::i2c::config::Config as I2cConfig;
use esp_idf_hal::i2c::{I2c, I2cDriver};
use esp_idf_hal::peripherals::Peripherals;
use esp_idf_hal::spi::config::{Config as SpiDeviceConfig, DriverConfig as SpiBusConfig, Duplex};
use esp_idf_hal::spi::{SpiDeviceDriver, SpiDriver, SPI3};
use esp_idf_hal::units::FromValueType;

use embedded_graphics::pixelcolor::Rgb565;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use mipidsi::models::ST7789;
use mipidsi::options::{Orientation, Rotation};
use mipidsi::Builder;

use crate::ui::display::{mipidsi_color_order, mipidsi_inversion};

use firmware_core::board::{
    BoardVariant, FemKind, MemoryVariant, PanelVariant, Role, HELTEC_V4_FEM_IDENTIFY_AUX_GPIO,
};
use firmware_core::heltec_probe::{
    format_chip, format_done, format_failure, format_fem, format_fem_unread, format_gpio45,
    format_header, format_i2c_scan, format_note, format_panel_drawn, format_panel_gate,
    format_panel_wiring, format_psram, format_vext, panel_gate, ChipFacts, PanelGate,
    PROBE_PANEL_COLOR_ORDER, PROBE_PANEL_INVERSION,
};

/// The wiring this build targets: R2 memory part + TFT/touch kit. The FEM
/// revision is detected at runtime and the SSD1306 scan uses the Bare table's
/// OLED rows separately.
const VARIANT: BoardVariant = BoardVariant::HeltecV4 {
    memory: MemoryVariant::R2,
    panel: PanelVariant::TftKit,
};

/// Same panel wiring as [`VARIANT`], used for the bare-board OLED pins.
const BARE_VARIANT: BoardVariant = BoardVariant::HeltecV4 {
    memory: MemoryVariant::R2,
    panel: PanelVariant::Bare,
};

/// The memory part this build is compiled for (quad PSRAM, 2 MB).
const CONFIGURED_MEMORY: MemoryVariant = MemoryVariant::R2;

/// Build-time PSRAM mode, set by `scripts/build-heltec-probe.sh` (the quad
/// sdkconfig overlay). `None` for a plain `--features heltec-probe` build,
/// which inherits the repo's octal `sdkconfig.defaults`; the formatter then
/// marks a 0 MB reading `conclusive=no` and prints an inconclusive note — the
/// targeted quad part cannot initialise under the octal mode either, so that
/// reading must never be turned into a memory-part verdict.
const PSRAM_BUILD_MODE: Option<&str> = option_env!("MESHCADET_HELTEC_PROBE_PSRAM_MODE");

/// How long the FEM LDO is allowed to settle before GPIO2 is read. The
/// documented minimum is 1 ms; 5 ms costs nothing at boot and gives the FEM's
/// own detect circuit margin.
const FEM_SETTLE_MS: u32 = 5;

/// How long the Vext rail is allowed to settle before the buses are scanned.
const VEXT_SETTLE_MS: u32 = 5;

/// Per-address I2C timeout (FreeRTOS ticks). Bounded so a stuck bus can never
/// hang the probe: 50 ticks is ~500 ms at the repo's 100 Hz tick.
const I2C_PROBE_TIMEOUT_TICKS: u32 = 50;

/// Panel geometry after the `Deg90` rotation (native framebuffer is 240x320).
const PANEL_WIDTH: i32 = 320;
const PANEL_HEIGHT: i32 = 240;

/// Every pin the Vext rail feeds (panel + touch). Configured as floating
/// inputs before Vext is enabled so no pin fights a load that is about to
/// power up. Sourced from the R2 TFT-kit table.
const VEXT_LOADS: [Role; 10] = [
    Role::LcdSck,
    Role::LcdMosi,
    Role::LcdCs,
    Role::LcdDc,
    Role::LcdRst,
    Role::LcdBacklight,
    Role::TouchSda,
    Role::TouchScl,
    Role::TouchRst,
    Role::TouchInt,
];

/// The concrete display type for the kit panel: SPI3 device + DC pin, ST7789,
/// hardware reset pin.
type PanelDisplay = mipidsi::Display<
    display_interface_spi::SPIInterface<
        SpiDeviceDriver<'static, SpiDriver<'static>>,
        PinDriver<'static, Output>,
    >,
    ST7789,
    PinDriver<'static, Output>,
>;

/// Look a role up in a claim table under the conservative `Unknown` FEM state.
///
/// Panicking is deliberate: if a pin cannot be resolved, driving a guessed pin
/// is exactly what this build must never do. Every role used here is an
/// unconditional row, and `firmware-core`'s table tests pin that.
fn gpio_of(variant: BoardVariant, role: Role) -> u8 {
    match variant.gpio_for(role, FemKind::Unknown) {
        Some(gpio) => gpio,
        None => panic!("board table has no {} row for {variant}", role),
    }
}

/// Create a GPIO driver from a raw GPIO number.
///
/// # Safety
///
/// [`AnyIOPin::steal`] is unsafe because it can alias a peripheral token. The
/// probe owns the whole pin set for its entire lifetime (`run()` never
/// returns), and this module keeps exactly one driver per pin at any instant —
/// the sequences below say explicitly when a driver is dropped before the same
/// pin is re-used (GPIO2's output → input → output transition).
fn any_pin(gpio: u8) -> AnyIOPin<'static> {
    unsafe { AnyIOPin::steal(gpio) }
}

fn describe<T: core::fmt::Debug>(context: &str) -> impl Fn(T) -> String + '_ {
    move |err| format!("{context}: {err:?}")
}

/// Write one pre-formatted probe block to the console, under the shared
/// serial-TX lock when that module exists (`hil` builds have no `serial_console`,
/// but they also have no frame-TX thread).
fn emit(text: &str) {
    #[cfg(not(feature = "hil"))]
    let _tx = crate::serial_console::lock_tx();

    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

/// Run one stage, printing (and counting) a failure instead of aborting.
fn stage<T>(failures: &mut usize, name: &str, f: impl FnOnce() -> Result<T, String>) -> Option<T> {
    match f() {
        Ok(value) => Some(value),
        Err(detail) => {
            emit(&format_failure(name, &detail));
            *failures += 1;
            None
        }
    }
}

/// Entry point. Called from `main()` in place of the normal app; never returns.
pub fn run() -> ! {
    // Route the ESP-IDF C logger through the same console lock this module
    // writes under, exactly like the production path does: a stray IDF log line
    // must never land inside a `probe:` line. (No logger call is made here.)
    #[cfg(not(feature = "hil"))]
    crate::serial_console::install();

    let mut failures = 0usize;

    emit(&format_header(env!("MESHCADET_BUILD_VERSION"), VARIANT));

    // ── 1. Chip: model, silicon revision, flash size, base MAC ──────────────
    // No peripheral or pin is touched by this stage.
    emit(&format_chip(&read_chip_facts()));
    emit(&format_psram(
        CONFIGURED_MEMORY,
        PSRAM_BUILD_MODE,
        psram_initialised(),
        psram_size_bytes(),
        spiram_heap_bytes(),
    ));

    let peripherals = match Peripherals::take() {
        Ok(peripherals) => peripherals,
        Err(err) => {
            emit(&format_failure(
                "peripherals",
                &format!("Peripherals::take failed: {err:?}"),
            ));
            emit(&format_done(1));
            idle(());
        }
    };
    // The pin tokens are intentionally dropped unused: every driver below is
    // created from a raw GPIO number via `any_pin`. Dropping them first makes
    // "no token is used after this line" explicit to a reader.
    let _ = peripherals.pins;
    let i2c0 = peripherals.i2c0;
    let i2c1 = peripherals.i2c1;
    let spi3 = peripherals.spi3;

    // ── 2. FEM identify (GPIO2/GPIO46/GPIO7) ────────────────────────────────
    let fem = stage(&mut failures, "fem", identify_fem);
    let fem = match fem {
        Some(fem) => fem,
        // Without the FEM sequence's hold state there is nothing safe to do
        // with the remaining pins; the log already names the failure.
        None => {
            emit(&format_done(failures));
            idle(());
        }
    };

    // ── 3. Vext (GPIO36, active LOW) ────────────────────────────────────────
    let vext = stage(&mut failures, "vext", || enable_vext(&fem));

    // ── 4. I2C scan: touch bus (GPIO47/48) ──────────────────────────────────
    let touch_sda = gpio_of(VARIANT, Role::TouchSda);
    let touch_scl = gpio_of(VARIANT, Role::TouchScl);
    let touch_acked = stage(&mut failures, "i2c bus=touch", || {
        i2c_scan(i2c0, touch_sda, touch_scl)
    })
    .unwrap_or_default();
    emit(&format_i2c_scan(
        "touch",
        touch_sda,
        touch_scl,
        &touch_acked,
    ));

    // ── 5. I2C scan: OLED bus (GPIO17/18) ───────────────────────────────────
    let oled_sda = gpio_of(BARE_VARIANT, Role::OledSda);
    let oled_scl = gpio_of(BARE_VARIANT, Role::OledScl);
    let oled_acked = stage(&mut failures, "i2c bus=oled", || {
        i2c_scan(i2c1, oled_sda, oled_scl)
    })
    .unwrap_or_default();
    emit(&format_i2c_scan("oled", oled_sda, oled_scl, &oled_acked));

    // ── 6. GPIO45 (touch INT / S3 boot strap) — informational only ──────────
    let touch_int = gpio_of(VARIANT, Role::TouchInt);
    if let Some(high) = stage(&mut failures, "gpio45", || read_gpio(touch_int)) {
        emit(&format_gpio45(high));
    }

    // ── 7. Panel: only for a confirmed touch kit with no SSD1306 ────────────
    let gate = panel_gate(&touch_acked, &oled_acked);
    emit(&format_panel_gate(gate));
    emit(&format_panel_wiring(VARIANT, fem.verdict().fem_kind()));

    let mut backlight = None;
    if gate == PanelGate::Run {
        let outcome = panel_test(
            spi3,
            gpio_of(VARIANT, Role::LcdSck),
            gpio_of(VARIANT, Role::LcdMosi),
            gpio_of(VARIANT, Role::LcdCs),
            gpio_of(VARIANT, Role::LcdDc),
            gpio_of(VARIANT, Role::LcdRst),
            gpio_of(VARIANT, Role::LcdBacklight),
        );
        backlight = outcome.backlight;
        match outcome.result {
            Ok(()) => emit(&format_panel_drawn(
                "red,green,blue,white full-screen, black border + contrasting diagonal",
            )),
            Err(detail) => {
                emit(&format_failure("panel", &detail));
                failures += 1;
            }
        }
    } else {
        emit(&format_note(
            "panel",
            &format!("skipped gate={} no_spi3_activity=yes", gate.as_str()),
        ));
    }

    // ── 8. Done: hold the last frame and the safe FEM state, never reboot ───
    emit(&format_done(failures));
    idle((fem, vext, backlight));
}

/// Idle forever without touching the console (no serial flooding).
///
/// The value is kept alive so every driver it owns stays configured: the FEM
/// hold pins stay driven LOW, the panel backlight stays HIGH. `black_box`
/// makes that keep-alive explicit instead of relying on drop-order subtleties.
fn idle<T>(keep_alive: T) -> ! {
    loop {
        std::hint::black_box(&keep_alive);
        FreeRtos::delay_ms(1000);
    }
}

// ── Chip / PSRAM facts ──────────────────────────────────────────────────────

/// `esp_chip_info_t` from `esp_chip_info.h`.
///
/// esp-idf-sys 0.37's bindings include `esp_system.h`, which in ESP-IDF v5.2
/// no longer pulls `esp_chip_info.h` in — hence this one declaration of the
/// public IDF C function (defined in `libesp_hw_support.a`) rather than a
/// revision number re-derived from raw eFuse bits here.
#[repr(C)]
struct EspChipInfo {
    model: u32,
    features: u32,
    revision: u16,
    cores: u8,
}

extern "C" {
    fn esp_chip_info(info: *mut EspChipInfo);
}

fn read_chip_facts() -> ChipFacts {
    let mut info = EspChipInfo {
        model: 0,
        features: 0,
        revision: 0,
        cores: 0,
    };
    // SAFETY: `esp_chip_info` writes exactly one `esp_chip_info_t` into the
    // pointer it is given; `EspChipInfo` mirrors that struct's layout
    // (u32, u32, u16, u8 with trailing padding).
    unsafe { esp_chip_info(&mut info) };

    let mut flash_bytes: u32 = 0;
    // SAFETY: the default flash chip is the one ESP-IDF itself booted from;
    // `esp_flash_get_size` only reads it. Any failure leaves `flash_bytes` at 0,
    // which the formatter reports as `flash_mb=unknown`.
    unsafe {
        let chip = esp_idf_svc::sys::esp_flash_default_chip;
        if chip.is_null() || esp_idf_svc::sys::esp_flash_get_size(chip, &mut flash_bytes) != 0 {
            flash_bytes = 0;
        }
    }

    let mut mac = [0u8; 6];
    // SAFETY: six writable bytes for a six-byte factory MAC.
    unsafe {
        esp_idf_svc::sys::esp_efuse_mac_get_default(mac.as_mut_ptr());
    }

    ChipFacts {
        model: info.model,
        revision: info.revision,
        cores: info.cores,
        flash_bytes,
        mac,
    }
}

fn psram_initialised() -> bool {
    // SAFETY: plain IDF state query, no arguments.
    unsafe { esp_idf_svc::sys::esp_psram_is_initialized() }
}

fn psram_size_bytes() -> usize {
    // SAFETY: plain IDF state query; returns 0 when PSRAM is not initialised.
    unsafe { esp_idf_svc::sys::esp_psram_get_size() }
}

fn spiram_heap_bytes() -> usize {
    // SAFETY: plain heap query. 0 when no PSRAM-backed heap exists.
    unsafe { esp_idf_svc::sys::heap_caps_get_total_size(esp_idf_svc::sys::MALLOC_CAP_SPIRAM) }
}

// ── FEM identify ────────────────────────────────────────────────────────────

/// The three GPIO2 reads the verdict is built from (true = HIGH).
#[derive(Clone, Copy, Debug)]
struct FemReads {
    raw_high: bool,
    pull_down_high: bool,
    pull_up_high: bool,
}

impl FemReads {
    fn verdict(&self) -> firmware_core::heltec_probe::FemVerdict {
        firmware_core::heltec_probe::fem_verdict(
            self.raw_high,
            self.pull_down_high,
            self.pull_up_high,
        )
    }
}

/// The FEM-safe state that stays held for the rest of the run: LDO on, CSD
/// and the identify companion line driven LOW (PA path disabled).
///
/// `reads` is `None` when GPIO2 could not be read (unlikely, but then the
/// verdict is `Unknown` and the pins are still held — the safe state never
/// depends on a successful read).
struct FemState {
    reads: Option<FemReads>,
    ldo: PinDriver<'static, Output>,
    csd: PinDriver<'static, Output>,
    aux: PinDriver<'static, Output>,
}

impl FemState {
    fn verdict(&self) -> firmware_core::heltec_probe::FemVerdict {
        match self.reads {
            Some(reads) => reads.verdict(),
            None => firmware_core::heltec_probe::FemVerdict::Unknown,
        }
    }
}

/// The documented identify sequence, in order:
///
/// 1. CSD (GPIO2) and the companion line (GPIO46) LOW **first**;
/// 2. only then the FEM LDO (GPIO7) HIGH;
/// 3. wait (≥1 ms);
/// 4. read GPIO2 floating, then with a pull-down, then with a pull-up;
/// 5. restore GPIO2 to driven-LOW for the rest of the run.
///
/// GPIO5 is not referenced anywhere in this sequence (see the module doc).
fn identify_fem() -> Result<FemState, String> {
    let csd_gpio = gpio_of(VARIANT, Role::FemCsd);
    let ldo_gpio = gpio_of(VARIANT, Role::FemLdo);
    let aux_gpio = HELTEC_V4_FEM_IDENTIFY_AUX_GPIO;

    // Step 1: both control lines LOW while the FEM is still unpowered.
    let mut csd = PinDriver::output(any_pin(csd_gpio)).map_err(describe("csd output"))?;
    csd.set_low().map_err(describe("csd low"))?;
    let mut aux = PinDriver::output(any_pin(aux_gpio)).map_err(describe("aux output"))?;
    aux.set_low().map_err(describe("aux low"))?;

    // Step 2: FEM LDO up. Nothing else is driven high in this build.
    let mut ldo = PinDriver::output(any_pin(ldo_gpio)).map_err(describe("fem ldo output"))?;
    ldo.set_high().map_err(describe("fem ldo high"))?;

    // Step 3: settle.
    FreeRtos::delay_ms(FEM_SETTLE_MS);

    // Step 4: hand GPIO2 over to the input path (dropping the output driver
    // resets the pad to a floating input) and read it three ways. A read
    // failure is recorded, not fatal: the hold state below is restored either
    // way and the verdict simply stays Unknown.
    drop(csd);
    let reads = read_fem_line(csd_gpio);

    // Step 5: back to the safe driven-LOW state and keep it there, whatever
    // the reads did.
    let mut csd = PinDriver::output(any_pin(csd_gpio)).map_err(describe("csd re-arm"))?;
    csd.set_low().map_err(describe("csd low"))?;

    let reads = match reads {
        Ok(reads) => {
            emit(&format_fem(
                reads.raw_high,
                reads.pull_down_high,
                reads.pull_up_high,
            ));
            Some(reads)
        }
        Err(detail) => {
            emit(&format_fem_unread(&detail));
            None
        }
    };
    Ok(FemState {
        reads,
        ldo,
        csd,
        aux,
    })
}

/// The three GPIO2 reads, in the documented order: floating, pull-down,
/// pull-up.
fn read_fem_line(csd_gpio: u8) -> Result<FemReads, String> {
    let raw_high = read_pin_with_pull(csd_gpio, Pull::Floating)?;
    let pull_down_high = read_pin_with_pull(csd_gpio, Pull::Down)?;
    let pull_up_high = read_pin_with_pull(csd_gpio, Pull::Up)?;
    Ok(FemReads {
        raw_high,
        pull_down_high,
        pull_up_high,
    })
}

/// One read of `gpio` as a pure input with the given internal pull. The driver
/// is dropped immediately, which resets the pad to a floating input so the next
/// read starts clean.
fn read_pin_with_pull(gpio: u8, pull: Pull) -> Result<bool, String> {
    let pin = PinDriver::input(any_pin(gpio), pull).map_err(describe("csd input"))?;
    let high = pin.is_high();
    drop(pin);
    Ok(high)
}

// ── Vext ────────────────────────────────────────────────────────────────────

/// Quiesce every Vext load pin, then enable the rail (drive GPIO36 LOW),
/// report its read-back level, and hand the still-driving pin back so it stays
/// LOW for the rest of the run.
fn enable_vext(fem: &FemState) -> Result<PinDriver<'static, InputOutput>, String> {
    // Every load pin becomes a floating input BEFORE the rail comes up, so no
    // pin can fight a powered-but-uninitialised panel/touch controller.
    for role in VEXT_LOADS {
        let gpio = gpio_of(VARIANT, role);
        let pin =
            PinDriver::input(any_pin(gpio), Pull::Floating).map_err(describe("vext load pin"))?;
        drop(pin); // leaves the pad a floating input
    }

    let vext_gpio = gpio_of(VARIANT, Role::VextEn);
    // INPUT_OUTPUT so the same driver can drive the (active LOW) enable and
    // read the pad back — no second driver is created for this pin.
    let mut vext = PinDriver::input_output(any_pin(vext_gpio), Pull::Floating)
        .map_err(describe("vext pin"))?;
    vext.set_low()
        .map_err(describe("vext enable (active low)"))?;
    FreeRtos::delay_ms(VEXT_SETTLE_MS);
    let high = vext.is_high();

    // The FEM hold state must outlive this call; touching it here documents
    // that enabling Vext does not release the FEM pins.
    let _ = fem.verdict();
    emit(&format_vext(high));
    // The caller keeps this driver alive, so GPIO36 stays LOW (rail enabled).
    Ok(vext)
}

// ── I2C scan ────────────────────────────────────────────────────────────────

/// Probe every 7-bit address on one bus and return the ones that ACKed.
///
/// A zero-length write sends START + address + STOP only; an ACK is success.
/// The driver is dropped (and `i2c_driver_delete`d) before returning, so the
/// pins are free for the panel's SPI3 reconfiguration.
fn i2c_scan<I2C: I2c + 'static>(i2c: I2C, sda: u8, scl: u8) -> Result<Vec<u8>, String> {
    let config = I2cConfig::new().baudrate(100_000u32.Hz());
    let mut driver =
        I2cDriver::new(i2c, any_pin(sda), any_pin(scl), &config).map_err(describe("i2c init"))?;

    let mut acked = Vec::new();
    for addr in 0x08u8..=0x77 {
        if driver.write(addr, &[], I2C_PROBE_TIMEOUT_TICKS).is_ok() {
            acked.push(addr);
        }
    }
    drop(driver);

    // Release the pads the I2C driver configured (it does not reset them on
    // delete): GPIO17/18 are re-used by the panel's SPI3 wiring.
    for gpio in [sda, scl] {
        if let Ok(pin) = PinDriver::input(any_pin(gpio), Pull::Floating) {
            drop(pin);
        }
    }
    Ok(acked)
}

// ── GPIO45 ──────────────────────────────────────────────────────────────────

fn read_gpio(gpio: u8) -> Result<bool, String> {
    let high = read_pin_with_pull(gpio, Pull::Floating)?;
    Ok(high)
}

// ── Panel test ──────────────────────────────────────────────────────────────

/// Result of [`panel_test`]. The backlight driver is handed back even when
/// bring-up fails, so a failed init still leaves the panel lit (the owner can
/// then tell "powered but blank" from "dead") while the log carries the reason.
struct PanelOutcome {
    result: Result<(), String>,
    backlight: Option<PinDriver<'static, Output>>,
}

/// Bring up the kit's ST7789 on SPI3 and draw an unmistakable test pattern.
///
/// Wiring (R2 TFT kit): SCK 17, MOSI 33 (no MISO — write-only 3-wire), CS 15,
/// DC 16, RST 18, backlight 21. The panel is initialised as a 240x320 ST7789
/// with `Deg90`, i.e. a 320x240 landscape surface.
fn panel_test(
    spi3: SPI3<'static>,
    sck: u8,
    mosi: u8,
    cs: u8,
    dc: u8,
    rst: u8,
    bl: u8,
) -> PanelOutcome {
    // Backlight on first, per the required sequence: the ST7789 is driven only
    // after the panel's rail and backlight are up. (There is no GRAM to
    // corrupt yet — this build never ran a previous frame.)
    let mut backlight = match PinDriver::output(any_pin(bl)) {
        Ok(driver) => driver,
        Err(err) => {
            return PanelOutcome {
                result: Err(format!("backlight pin: {err:?}")),
                backlight: None,
            }
        }
    };
    if let Err(err) = backlight.set_high() {
        return PanelOutcome {
            result: Err(format!("backlight high: {err:?}")),
            backlight: Some(backlight),
        };
    }

    let result = bring_up_panel(spi3, sck, mosi, cs, dc, rst);
    match result {
        Ok(()) => PanelOutcome {
            result: Ok(()),
            backlight: Some(backlight),
        },
        Err(detail) => PanelOutcome {
            result: Err(detail),
            backlight: Some(backlight),
        },
    }
}

/// The fallible half of [`panel_test`]: bus, device, controller init and the
/// colour phases.
fn bring_up_panel(
    spi3: SPI3<'static>,
    sck: u8,
    mosi: u8,
    cs: u8,
    dc: u8,
    rst: u8,
) -> Result<(), String> {
    let bus = SpiDriver::new(
        spi3,
        any_pin(sck),
        any_pin(mosi),
        Option::<AnyIOPin>::None, // no MISO: the panel is write-only
        &SpiBusConfig::new(),
    )
    .map_err(describe("spi3 bus"))?;

    let device_config = SpiDeviceConfig::new()
        .baudrate(40u32.MHz().into())
        .duplex(Duplex::Half)
        .write_only(true);
    let device = SpiDeviceDriver::new(bus, Some(any_pin(cs)), &device_config)
        .map_err(describe("spi3 device"))?;

    let dc = PinDriver::output(any_pin(dc)).map_err(describe("panel dc pin"))?;
    let rst = PinDriver::output(any_pin(rst)).map_err(describe("panel rst pin"))?;

    let interface = display_interface_spi::SPIInterface::new(device, dc);
    let mut delay = FreeRtos;
    let mut display = Builder::new(ST7789, interface)
        .display_size(240, 320)
        .orientation(Orientation::new().rotate(Rotation::Deg90))
        // Stated, not inherited from mipidsi's defaults, and read from the same
        // constants `format_panel_wiring` prints — so the `inversion=` in the
        // log is always the polarity this builder actually sent. Historically
        // these two calls were absent: the run silently took
        // `ColorInversion::default() == Normal` (INVOFF), the panel showed
        // complements, and the log could not say whether the probe had driven
        // INVOFF or INVON. That ambiguity cost a wrong board-table entry — see
        // `firmware_core::board::HELTEC_V4_TFT_KIT_PANEL`.
        .color_order(mipidsi_color_order(PROBE_PANEL_COLOR_ORDER))
        .invert_colors(mipidsi_inversion(PROBE_PANEL_INVERSION))
        .reset_pin(rst)
        .init(&mut delay)
        .map_err(|err| format!("mipidsi ST7789 init: {err:?}"))?;

    // Full-screen colour phases with a border and a diagonal in a contrasting
    // colour: colour order (R/B swap), inversion (R<->C), orientation and any
    // partial-panel offset are all visible in one glance per phase.
    let phases: [(Rgb565, Rgb565); 4] = [
        (Rgb565::RED, Rgb565::WHITE),
        (Rgb565::GREEN, Rgb565::BLACK),
        (Rgb565::BLUE, Rgb565::WHITE),
        (Rgb565::WHITE, Rgb565::RED),
    ];
    for (fill, accent) in phases {
        draw_phase(&mut display, fill, accent)
            .map_err(|err| format!("panel draw (fill={fill:?}): {err}"))?;
        FreeRtos::delay_ms(800);
    }

    // Leave the last phase (white + red accent) in GRAM; the caller keeps the
    // backlight HIGH and never sends another frame.
    Ok(())
}

/// Draw one colour phase: solid fill, 4 px border, and the TL→BR diagonal.
fn draw_phase(display: &mut PanelDisplay, fill: Rgb565, accent: Rgb565) -> Result<(), String> {
    display
        .clear(fill)
        .map_err(|err| format!("clear: {err:?}"))?;

    let border = Rectangle::new(
        Point::new(2, 2),
        Size::new((PANEL_WIDTH - 4) as u32, (PANEL_HEIGHT - 4) as u32),
    );
    border
        .into_styled(PrimitiveStyle::with_stroke(accent, 4))
        .draw(display)
        .map_err(|err| format!("border: {err:?}"))?;

    Line::new(
        Point::new(4, 4),
        Point::new(PANEL_WIDTH - 4, PANEL_HEIGHT - 4),
    )
    .into_styled(PrimitiveStyle::with_stroke(accent, 3))
    .draw(display)
    .map_err(|err| format!("diagonal: {err:?}"))?;

    Ok(())
}
