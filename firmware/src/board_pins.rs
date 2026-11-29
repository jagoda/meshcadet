// SPDX-License-Identifier: GPL-3.0-only
//! Board selection and the one place board-table data becomes hardware.
//!
//! ADR-0016 D3 slice (c). Before this module, `firmware/src/` carried its own
//! copy of the T-Deck Plus pin numbers — as `peripherals.pins.gpioNN` field
//! accesses in `main.rs`, as `PIN_*` constants in `radio.rs`, and as prose in
//! half a dozen module docs. `firmware_core::board` already owns the single,
//! host-tested claim table for every board (`T_DECK_PLUS_CLAIMS` and
//! friends). This module deletes the firmware's copy and reads the table
//! instead.
//!
//! # The rule this module enforces: move, do not retype
//!
//! No GPIO number is written anywhere in `firmware/src/` as part of slice (c).
//! Every pin is named by its [`Role`], and [`gpio`] resolves that role against
//! [`BOARD`]'s claim table at compile time. There is exactly one exception —
//! the `--features diagnostics` SPI2 bus-hold probe, whose pin the table
//! deliberately reserves rather than hands out — and it is documented and
//! confined to one `const` in this file.
//!
//! # Why a `Role` lookup and not a copied constant
//!
//! A copy is correct today and wrong silently tomorrow. A lookup cannot drift:
//! a role the table does not claim is a **compile error**, not a default, and
//! [`BOUND_ROLES`] is checked at compile time to be fully claimed and to
//! resolve to *pairwise distinct* GPIOs (see the `const` block at the bottom of
//! this file). That distinctness check is the replacement for the only
//! compile-time guarantee the old `peripherals.pins.gpioNN` spelling gave us —
//! that one physical pin is not handed to two drivers.
//!
//! # Why `AnyIOPin::steal` rather than a `match` from `u8` to `GpioNN`
//!
//! `esp-idf-hal`'s pin singletons are distinct types, so a table-derived `u8`
//! cannot select one by type. ADR-0016 D3 anticipated a `match` from the
//! claimed `u8` to the concrete `GpioNN`; `GpioNN`'s *name* is the pin number,
//! so that match would put every number back into `firmware/src/` as an
//! identifier and defeat the point of the slice. `AnyIOPin::steal` reaches the
//! same hardware from the number directly, and this crate already uses exactly
//! that pattern for its board-table-driven Heltec probe
//! (`firmware/src/heltec_probe.rs::any_pin`) — the precedent this module
//! follows, with the safety argument spelled out once in [`any_pin`].
//!
//! The `Pin` type-level "used once" check is genuinely lost by that choice, so
//! it is replaced by a stronger one: the compile-time distinctness check over
//! [`BOUND_ROLES`], which proves the *table* never routes two roles this
//! firmware binds to the same GPIO.

#[cfg(feature = "board-heltec-v4")]
use esp_idf_hal::adc::ADCCH0;
#[cfg(not(feature = "board-heltec-v4"))]
use esp_idf_hal::adc::ADCCH3;
use esp_idf_hal::adc::ADCU1;
#[cfg(feature = "board-heltec-v4")]
use esp_idf_hal::delay::FreeRtos;
#[cfg(feature = "board-heltec-v4")]
use esp_idf_hal::gpio::InputOutput;
use esp_idf_hal::gpio::{ADCPin, AnyIOPin, Input, Output, Pin, PinDriver, PinId, Pull};
use esp_idf_hal::sys::EspError;
use firmware_core::board::{BoardVariant, FemKind, Role};
#[cfg(feature = "board-heltec-v4")]
use firmware_core::board::{FemMode, MemoryVariant, PanelVariant};

// ── Board selection ──────────────────────────────────────────────────────────

/// **The** board selection point for this firmware build.
///
/// Everything board-specific in `firmware/src/` resolves through this one
/// constant: pin bindings here, and the boot-time pin-map dump in
/// `crate::board_diag`. A second board is a second value of this constant plus
/// its own row in `firmware_core::board`'s table set — not an edit spread over
/// many files. Slice (d) owns making that selection a build feature; slice (c)
/// only collapses the existing T-Deck selection into one place.
///
/// The T-Deck Plus is the default target (`docs/adr/0016-board-abstraction.md`
/// D3: "The default target is the T-Deck, stated in one place and asserted by
/// a test"). The `const` check at the bottom of this file asserts it. A
/// `#[cfg(test)]` test cannot: this crate's `[[bin]]` sets `harness = false`,
/// so its own tests type-check at most and never execute — see the ADR's D3
/// note and `firmware/src/ui/mod.rs`'s "Tests" section.
///
/// Slice (d) turns this into a Cargo feature selector. The feature chooses a
/// *table*, not a driver branch: `BOARD` is the single value every pin lookup
/// and every board-profile lookup resolves through, and the default build's
/// value is still exactly `TDeckPlus`.
#[cfg(not(feature = "board-heltec-v4"))]
pub const BOARD: BoardVariant = BoardVariant::TDeckPlus;

/// Heltec WiFi LoRa 32 V4 with the memory part and panel kit **measured by
/// the owner's probe**:
/// - memory R2: `Found 2MB PSRAM device` (quad);
/// - panel TFT kit: ST7789 + CHSC6x, no bare OLED at 0x3C/0x3D on 17/18.
///
/// The FEM part (KCT8103L, V4.3) is a runtime fact in the board model; this
/// build uses the measured value to resolve the CTX (GPIO5) role. The radio is
/// given [`crate::radio::TxPath::Fem`] with `FemMode::Pa22`, and
/// [`crate::radio::Radio::transmit`] sequences CTX around every keyed TX. See
/// that type and [`TX_PATH`].
#[cfg(feature = "board-heltec-v4")]
pub const BOARD: BoardVariant = BoardVariant::HeltecV4 {
    memory: MemoryVariant::R2,
    panel: PanelVariant::TftKit,
};

/// Runtime-detected FEM part for [`BOARD`].
///
/// The T-Deck Plus has no external front end, so every FEM-gated claim is
/// inactive and `Role` lookups are FEM-independent. The Heltec build uses the
/// owner's **measured** part: GPIO2 reads HIGH against an internal pull-down
/// (strongly driven), which the probe's verdict maps to KCT8103L / V4.3. This
/// is a build-time stand-in for the probe's runtime reading — the value only
/// selects pin roles here, never enables a PA path.
#[cfg(not(feature = "board-heltec-v4"))]
pub const FEM: FemKind = FemKind::Unknown;
#[cfg(feature = "board-heltec-v4")]
pub const FEM: FemKind = FemKind::Kct8103L;

/// The radio's TX-path permission for this build.
///
/// The T-Deck has no FEM: its SX1262 PA is the whole transmit path, so
/// [`crate::radio::TxPath::Direct`] preserves the existing behaviour exactly.
///
/// The Heltec V4 has a KCT8103L FEM with **no TX bypass** — every TX is a
/// PA-path TX. The radio is therefore handed `FemMode::Pa22`, and
/// `Radio::transmit` validates the programmed drive against the PA clamp
/// before any SPI, raises CTX (GPIO5) for the keyed interval, and drives it low
/// again on every exit path. The compile-time assertion at the bottom of this
/// file pins that this exact pair accepts [`RADIO_POWER_DBM`] and refuses 22
/// dBm requested directly at the radio.
#[cfg(not(feature = "board-heltec-v4"))]
pub const TX_PATH: crate::radio::TxPath = crate::radio::TxPath::Direct;
#[cfg(feature = "board-heltec-v4")]
pub const TX_PATH: crate::radio::TxPath = crate::radio::TxPath::Fem {
    kind: FEM,
    mode: FemMode::Pa22,
};

/// SX1262 drive programmed by `SetTxParams`, in dBm (1 dBm per LSB).
///
/// This is deliberately **not** the board's antenna fact. The T-Deck has no
/// FEM, so its radio drive equals [`BoardProfile::antenna_power_dbm`] (22).
/// The Heltec's desired 22 dBm antenna output is produced through the fitted
/// FEM's PA path, so the safe radio drive is the PA-path mapping — 9 dBm for
/// the measured KCT8103L, 11 dBm for a GC1109 — derived through
/// [`radio_dbm_for_antenna`] rather than retyped. **This is the value written
/// to `SetTxParams`**; the 22 dBm antenna figure must never be requested at the
/// radio on this board. `TX_PATH`/`RADIO_POWER_DBM` are checked against each
/// other at compile time below.
#[cfg(not(feature = "board-heltec-v4"))]
pub const RADIO_POWER_DBM: u8 = BOARD.profile().antenna_power_dbm;
#[cfg(feature = "board-heltec-v4")]
pub const RADIO_POWER_DBM: u8 = match BOARD
    .profile()
    .radio_dbm_for_antenna(FEM, FemMode::Pa22)
{
    Ok(dbm) => dbm,
    Err(_) => panic!("the measured FEM must have a PA-path drive for the board's antenna power"),
};

/// SX1262 TCXO supply from the selected board's profile.
///
/// The T-Deck Plus reference is 1.6 V; the owner measured the Heltec V4 (V4.3)
/// at 1.8 V. This is passed into `Radio::init`, which programs
/// `SetDIO3AsTcxoCtrl` with it — the rest of the radio bring-up (TCXO startup
/// delay, calibration, DIO2 RF switch) is unchanged from the existing driver.
pub const TCXO: firmware_core::board::TcxoVoltage = BOARD.profile().radio_tcxo;

/// Which pipeline stage applies this board's raw→logical touch transform.
///
/// Read by `ui::platform::dispatch_touch`, which must apply the transform
/// **exactly once**: [`BOARD`]'s own `touch_transform_stage` states whose job
/// it is, so a board never gets two transforms (which compose into a net
/// rotation — see `firmware_core::ui::chsc6x::TouchTransformStage`). Named
/// here, next to [`TCXO`] and the other board-derived consts, so the dispatch
/// call site has no `cfg` and no implicit default of its own.
pub const TOUCH_TRANSFORM_STAGE: firmware_core::ui::chsc6x::TouchTransformStage =
    BOARD.touch_transform_stage();

/// The GPIO [`BOARD`]'s claim table assigns to `role`, as a compile-time
/// constant.
///
/// A role the selected board does not claim is a compile error wherever this is
/// used in a `const`/`static`/`const`-generic position, and a boot-time panic
/// anywhere else — never a silent default. [`BOUND_ROLES`] makes that
/// compile-time for the whole set at once.
pub const fn gpio(role: Role) -> u8 {
    match role_gpio(role) {
        Some(gpio) => gpio,
        None => panic!("role is not claimed by the selected board's pin table"),
    }
}

/// `const` form of [`gpio`] for callers that need to handle absence.
const fn role_gpio(role: Role) -> Option<u8> {
    BOARD.gpio_for(role, FEM)
}

/// Every role this firmware binds, and therefore every role [`BOARD`]'s table
/// must claim.
///
/// Source of the two compile-time guarantees at the bottom of this file:
/// **completeness** (each of these is claimed) and **distinctness** (no two of
/// them share a GPIO). Add a role here when a driver starts binding it.
#[cfg(not(feature = "board-heltec-v4"))]
pub const BOUND_ROLES: &[Role] = &[
    // Board bring-up (main.rs step 4).
    Role::BoardPowerOn,
    // Shared SPI2 bus (radio + LCD).
    Role::RadioSck,
    Role::RadioMosi,
    Role::RadioMiso,
    // Radio device (radio.rs).
    Role::RadioCs,
    Role::RadioRst,
    Role::RadioBusy,
    Role::RadioDio1,
    // LCD device (ui/display.rs + ui_task.rs).
    Role::LcdCs,
    Role::LcdDc,
    Role::LcdRst,
    Role::LcdBacklight,
    // I2C1 — GT911 touch + ESP32-C3 keyboard co-processor.
    Role::TouchSda,
    Role::TouchScl,
    // Onboard I2S speaker ("buzzer").
    Role::I2sBck,
    Role::I2sWs,
    Role::I2sDout,
    // Trackball.
    Role::TrackballUp,
    Role::TrackballDown,
    Role::TrackballLeft,
    Role::TrackballRight,
    Role::TrackballClick,
    // GNSS UART1.
    Role::GnssTx,
    Role::GnssRx,
    // Battery ADC divider.
    Role::BatteryAdc,
];

/// Roles the Heltec V4 slice (d1) build binds.
///
/// Deliberately **not** included: `TouchInt` (GPIO45 is an ESP32-S3 boot strap
/// and is actively driven by the touch controller — this build never configures
/// it as an output; the CHSC6x polls, so the line is not needed at all),
/// `BoardPowerOn` (no such T-Deck rail on this board), keyboard/trackball
/// roles (those peripherals are absent or out of scope on this slice), and the
/// FEM identify companion GPIO46 (on a KCT8103L V4.3 board it is not a FEM
/// line; this build holds the FEM off with CSD/CTX/LDO only).
///
/// `Role::Buzzer` **is** bound — see [`BUZZER_FITTED`] for the kit-only gate
/// that decides whether the build may drive it.
#[cfg(feature = "board-heltec-v4")]
pub const BOUND_ROLES: &[Role] = &[
    // Radio SPI2 (dedicated bus; the LCD is on SPI3).
    Role::RadioSck,
    Role::RadioMosi,
    Role::RadioMiso,
    Role::RadioCs,
    Role::RadioRst,
    Role::RadioBusy,
    Role::RadioDio1,
    // FEM control: CSD/CTX are driven LOW while VFEM is still off, then VFEM
    // is raised and settled before CSD goes high. CTX is handed to the radio
    // after bring-up and only raised for a keyed TX.
    Role::FemCsd,
    Role::FemCtx,
    Role::FemLdo,
    // Vext, active LOW.
    Role::VextEn,
    // Display SPI3, write-only (no MISO) + digital backlight.
    Role::LcdSck,
    Role::LcdMosi,
    Role::LcdCs,
    Role::LcdDc,
    Role::LcdRst,
    Role::LcdBacklight,
    // CHSC6x touch on I2C0 (the probe-proven controller). TouchRst is driven
    // low->high by the driver init.
    Role::TouchSda,
    Role::TouchScl,
    Role::TouchRst,
    // GNSS UART1 (the R2 TFT-kit table claims these; the existing driver
    // simply has pins to bind).
    Role::GnssTx,
    Role::GnssRx,
    // Battery ADC + its switched-divider enable (Heltec V4 schematic:
    // R27/R28 390k/100k, Q5/Q6 gated by ADC_Ctrl GPIO37).
    Role::BatteryAdc,
    Role::AdcCtrl,
    // GNSS module power/reset/standby (crate::gnss_power, Heltec only — the
    // T-Deck binds none of them, so it gains no GPIO writes). Their ACTIVE
    // LEVELS are not in this table and cannot be: `Kind::Output` says a pin is
    // driven, never what a level means. They live in
    // `firmware_core::board::GnssPowerLines` + `gnss_power()` and are sourced
    // there; a board that binds these roles without recording them answers
    // `GnssPower::Unsourced` and is driven not at all (fail closed).
    Role::GnssEn,
    Role::GnssRst,
    Role::GnssStandby,
    // The kit's passive piezo, driven as LEDC PWM by `ui::heltec_buzzer` —
    // only when [`BUZZER_FITTED`] holds. `BOUND_ROLES` must list every role
    // this firmware binds (the `const` check at the bottom of this file
    // proves each is claimed and pairwise distinct), and GPIO6 is distinct
    // from every other role here.
    Role::Buzzer,
];

/// Whether this build may drive the kit's buzzer (`Role::Buzzer`, GPIO6 on the
/// R2 TFT kit).
///
/// **Kit-only hardware.** The buzzer is a Heltec expansion-kit accessory that
/// snaps into one of the kit's rear slots and connects over its B2B expansion
/// bus (Heltec's kit guide: <https://wiki.heltec.org/docs/devices/
/// open-source-hardware/esp32-series/lora-32/wifi-lora-32-expansion-kit/
/// sensor-setting>). It is not a part on the bare V4 board — there GPIO6 is
/// only a header pin (`GPIO6, ADC1_CH5, TOUCH6` in the V4 datasheet) whose load
/// is whatever the owner wired to it. Driving a pin with an unknown load is
/// exactly what this module's claim table exists to prevent, so the bare-
/// panel variant must never drive it.
///
/// Hence the gate is the *panel variant*: `TftKit` (the kit is fitted) yes,
/// `Bare` no. This is a compile-time fact — the `board-heltec-v4` feature
/// selects `HeltecV4 { memory: R2, panel: TftKit }` and the `const` check at
/// the bottom of this file refuses any other pairing — so on every image this
/// firmware can currently produce it is `true`; the gate is here so that a
/// future bare-panel build is silent by construction rather than by remembering
/// to edit `main.rs`.
/// The "may drive it" answer is a host-tested board fact, not a second
/// opinion: `BoardVariant::buzzer_fitted` and the claim table it reads are
/// pinned by `firmware-core::board`'s
/// `buzzer_role_and_kit_only_gate_are_pinned`.
#[cfg(feature = "board-heltec-v4")]
pub const BUZZER_FITTED: bool = BOARD.buzzer_fitted();

// ── Binding ──────────────────────────────────────────────────────────────────

/// Create the pin singleton for `role` from its table GPIO number.
///
/// Lifetime is `'static`: the `Pins` set is taken once in `main()` and never
/// rebuilt, so a table-derived pin cannot outlive its owner.
pub fn pin(role: Role) -> AnyIOPin<'static> {
    any_pin(gpio(role))
}

/// Create a plain GPIO output driver on `role`'s pin.
///
/// # Errors
///
/// Propagates `gpio_config`/`gpio_set_level` failures from `esp-idf-hal`,
/// exactly as the `PinDriver::output(peripherals.pins.gpioNN)` call this
/// replaces did.
pub fn output(role: Role) -> Result<PinDriver<'static, Output>, EspError> {
    PinDriver::output(pin(role))
}

/// Create a plain GPIO input driver on `role`'s pin with the given pull.
///
/// # Errors
///
/// Propagates `gpio_config`/`gpio_set_pull` failures from `esp-idf-hal`,
/// exactly as the `PinDriver::input(peripherals.pins.gpioNN, pull)` call this
/// replaces did.
pub fn input(role: Role, pull: Pull) -> Result<PinDriver<'static, Input>, EspError> {
    PinDriver::input(pin(role), pull)
}

/// The battery-divider pin, addressed by `Role::BatteryAdc`.
///
/// `esp-idf-hal` selects an ADC channel through the *pin type*
/// (`Gpio4: ADCPin<AdcChannel = ADCCH3<ADCU1>>`), and there is no `ADCPin` impl
/// for a table-derived pin. [`AdcPin`] re-attaches the channel the HAL would
/// have derived from that type. The pairing below is the same hardware fact
/// `firmware-core::board` records (`Role::BatteryAdc`, `Kind::Analog`):
/// ADC1_CH3 on the T-Deck (GPIO4), ADC1_CH0 on the Heltec V4 (GPIO1).
pub fn battery_adc() -> AdcPin {
    AdcPin {
        gpio: gpio(Role::BatteryAdc),
    }
}

/// An ADC pin addressed by GPIO number instead of by `GpioNN` type.
///
/// Only [`battery_adc`] constructs one, so the `AdcChannel` type is a constant
/// of this module rather than a variable. See that function's doc.
pub struct AdcPin {
    gpio: u8,
}

impl Pin for AdcPin {
    fn pin(&self) -> PinId {
        self.gpio
    }
}

impl ADCPin for AdcPin {
    #[cfg(feature = "board-heltec-v4")]
    type AdcChannel = ADCCH0<ADCU1>;
    #[cfg(not(feature = "board-heltec-v4"))]
    type AdcChannel = ADCCH3<ADCU1>;
}

/// `AnyIOPin` for a raw GPIO number — the direct table-to-hardware step.
///
/// # Safety
///
/// [`AnyIOPin::steal`] is unsafe because it can alias a peripheral token.
/// Both conditions the HAL asks for hold here:
///
/// * **One owner.** `Peripherals::take()` runs exactly once, in `main()`, and
///   `run()` never returns. `main.rs` drops `peripherals.pins` immediately
///   after taking `Peripherals` (`let _ = peripherals.pins;`), so no `GpioNN`
///   token exists that could be turned into a second driver for the same pin.
/// * **One driver per pin.** Every GPIO number this module produces comes from
///   [`gpio`], and the `const` checks below prove the roles in [`BOUND_ROLES`]
///   resolve to pairwise distinct GPIOs. Each role is bound at exactly one call
///   site, so no pin is claimed twice.
///
/// This is the same pattern and the same argument as
/// `firmware/src/heltec_probe.rs::any_pin`, which predates this module.
fn any_pin(gpio: u8) -> AnyIOPin<'static> {
    // SAFETY: see this function's doc — unique `Peripherals` owner, no
    // surviving `GpioNN` token, and `BOUND_ROLES` proves distinct GPIOs.
    unsafe { AnyIOPin::steal(gpio) }
}

// ── Diagnostics-only probe pin (the one non-role pin) ────────────────────────

/// SPI2 bus-hold GPIO-toggle probe (D9/D11, `docs/perf/collection-kit.md`
/// Part F). Compiled in only with `--features diagnostics` — see
/// [`crate::radio::Radio`]'s `write_cmd`/`spi_transfer` bracketing and
/// `docs/perf/ui-perf-baseline.md` §9.1.
///
/// **Chosen pin: GPIO 39 (`BOARD_SDCARD_CS` per LilyGo `utilities.h`).**
/// Rationale, in order:
/// - **Genuinely free.** MeshCadet has no SD-card driver anywhere in this
///   workspace; this is the only pin on the whole board whose *sole*
///   documented function this firmware does not use for anything, so claiming
///   it perturbs no other peripheral.
/// - **Not a strapping pin** (ESP32-S3 strapping is GPIO0/3/45/46 only) and
///   not one of the fixed USB-D+/D- pins (GPIO19/20, already committed to
///   `CONFIG_ESP_CONSOLE_USB_SERIAL_JTAG`) — safe to drive from first boot. It
///   sits in the same GPIO39-42 JTAG-alternate-function group as the shared
///   SPI2 lines and the backlight pin, all already repurposed as plain GPIO in
///   this exact firmware — GPIO39 following the same precedent is nothing new
///   for this board.
/// - **Physically reachable.** It breaks out to the microSD card slot's CS
///   pad — a standard-pitch solder point on the card slot, not a fine-pitch IC
///   leg — easy to land a scope hook or probe clip on without disturbing any
///   active signal.
/// - **Caveat, stated once here so it travels with the pin:** GPIO39
///   physically shares SPI2's SCK/MOSI/MISO lines with the LCD and radio (only
///   CS is dedicated per device). With no microSD card inserted (the normal
///   state — this firmware never talks to one) the pad is otherwise
///   unconnected and toggling it is side-effect-free. **Remove any microSD card
///   before running the Part F probe** — a card left in the slot could
///   otherwise be woken by the shared clock and drive MISO while the radio is
///   mid-transaction.
///
/// # Why this pin has no `Role`
///
/// The T-Deck table claims GPIO39 as `Role::BoardReserved(39)` with
/// `Kind::Reserved` — "board-owned; firmware must not touch it" — precisely so
/// a driver cannot ask for it. The probe is a deliberate,
/// `diagnostics`-only exception to that, and inventing a `Role` for it would
/// weaken the board model for a debug build. This is therefore the **only**
/// raw GPIO number left in `firmware/src/`, it is compiled out of every
/// production build, and it is confined to this module so the exception stays
/// greppable: `rg '39' firmware/src/board_pins.rs`.
///
/// # Errors
///
/// Propagates `gpio_config` failures, exactly as the literal call this
/// replaces did.
#[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
pub fn spi_probe() -> Result<PinDriver<'static, Output>, EspError> {
    PinDriver::output(any_pin(SPI_PROBE_GPIO))
}

/// See [`spi_probe`]: the one pin the board table reserves and the firmware
/// still binds.
#[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
const SPI_PROBE_GPIO: u8 = 39;

// ── Heltec V4 board bring-up (slice d1) ─────────────────────────────────────

/// Every pin the Heltec Vext rail feeds (panel + touch). Configured as
/// floating inputs **before** the rail is enabled so no pin fights a load that
/// is about to power up. This is the probe's proven list and order
/// (`firmware/src/heltec_probe.rs::VEXT_LOADS`), copied rather than
/// re-derived; `TouchInt` is on the list only so GPIO45 is left a floating
/// input, never an output.
#[cfg(feature = "board-heltec-v4")]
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
    // GPIO45 is an ESP32-S3 boot strap and the touch controller drives it.
    // Configuring it as a floating input and then dropping the driver leaves
    // the pad alone; it is never an output on this board.
    Role::TouchInt,
];

/// How long the FEM LDO is allowed to settle before CSD is asserted. Same
/// 5 ms as the probe (`FEM_SETTLE_MS`), which measured this path on the
/// owner's board; the documented minimum is 1 ms.
#[cfg(feature = "board-heltec-v4")]
const FEM_SETTLE_MS: u32 = 5;

/// How long the Vext rail is allowed to settle after it is enabled. Same 5 ms
/// as the probe (`VEXT_SETTLE_MS`), which measured this path on the owner's
/// board.
#[cfg(feature = "board-heltec-v4")]
const VEXT_SETTLE_MS: u32 = 5;

/// How long the FEM is allowed to switch its internal TX/RX path after CTX is
/// asserted, before the SX1262 is keyed.
///
/// The hardware review's documented FEM power-up minimum is **≥1 ms**
/// (Meshtastic uses 1–5 ms; MeshCore 1 ms). This build uses the 5 ms measured
/// value already applied to the VFEM→CSD edge, so both sequencing edges share
/// one measured settle rather than inventing a second number. The wait happens
/// after VFEM and CSD have been up for the whole boot; it cannot mask the
/// "CTX before the LDO settled" hazard, which is excluded structurally because
/// [`FemTxGate`] can only be constructed at the end of
/// [`heltec_early_init`].
#[cfg(feature = "board-heltec-v4")]
const FEM_CTX_SETTLE_MS: u32 = FEM_SETTLE_MS;

/// Drivers that must stay alive for the whole run so the FEM stays powered in
/// its RX state and the Vext rail stays enabled.
///
/// CTX (GPIO5) deliberately lives in [`FemTxGate`] instead: it is the one FEM
/// line the radio toggles per TX, and keeping it out of this drop-only holder
/// makes the transition the radio's responsibility rather than a pin left in a
/// fixed state.
#[cfg(feature = "board-heltec-v4")]
pub struct HeltecHold {
    /// GPIO2 — FEM CSD, held HIGH (LNA/chip enabled).
    _fem_csd: PinDriver<'static, Output>,
    /// GPIO7 — FEM LDO/VFEM, held HIGH (FEM powered for the LNA and PA).
    _fem_ldo: PinDriver<'static, Output>,
    /// GPIO36 — Vext, active LOW, held LOW (external rail enabled).
    _vext: PinDriver<'static, InputOutput>,
}

/// The KCT8103L TX-path control line (CTX, GPIO5), owned by the radio for the
/// rest of the run.
///
/// Only [`heltec_early_init`] can construct this, and only after VFEM (GPIO7)
/// has been high and settled and CSD (GPIO2) has been asserted. That makes the
/// review's ordering rule structural rather than a comment a future edit can
/// violate: there is no value of this type that exists while the FEM is
/// unpowered, so [`FemTxGate::raise`] cannot drive CTX into an unpowered part.
///
/// `Radio::transmit` is the only caller: it raises CTX for the keyed interval
/// and lowers it on the way out — including every error path — leaving the FEM
/// on the RX/LNA path (CTX low, CPS/DIO2 low) after each attempt.
#[cfg(feature = "board-heltec-v4")]
pub struct FemTxGate {
    ctx: PinDriver<'static, Output>,
}

#[cfg(feature = "board-heltec-v4")]
impl FemTxGate {
    /// Assert CTX and wait the FEM's TX/RX switch settle before the radio is
    /// keyed.
    ///
    /// The caller must only key the radio **after** this returns `Ok`; on error
    /// it must call [`Self::lower`] and abandon the TX without issuing `SetTx`.
    pub fn raise(&mut self) -> Result<(), EspError> {
        self.ctx.set_high()?;
        FreeRtos::delay_ms(FEM_CTX_SETTLE_MS);
        log::debug!(
            "board: FEM CTX high — PA path selected (VFEM/CSD already up), {} ms settle",
            FEM_CTX_SETTLE_MS,
        );
        Ok(())
    }

    /// Drive CTX low — the PA path's safe, non-keyed level.
    ///
    /// Best-effort by design: this runs on TX completion and on every TX error
    /// path, where a GPIO write failure must not replace the caller's typed
    /// error. A failure is logged at error level because it means the PA path
    /// may still be selected; the caller has already put the radio back in
    /// standby by then, and no further TX is keyed from this attempt.
    pub fn lower(&mut self) {
        if let Err(e) = self.ctx.set_low() {
            log::error!(
                "board: FEM CTX low FAILED ({e:?}) — PA path may remain selected; radio is in standby"
            );
        }
    }
}

/// Power the FEM, quiesce every Vext load pin, then enable Vext.
///
/// The order is the probe's proven sequence, extended from identify to RX/PA
/// readiness:
/// 1. CSD (GPIO2) and CTX (GPIO5) driven LOW first, while VFEM is still off
///    (the probe's back-power rule: no control line high into an unpowered
///    part);
/// 2. FEM LDO/VFEM (GPIO7) HIGH, then wait [`FEM_SETTLE_MS`];
/// 3. CSD HIGH — the FEM's chip path is enabled only after VFEM settled;
/// 4. CTX LOW, re-asserted after CSD, then handed to the returned
///    [`FemTxGate`]. CTX is the PA path's select line and is only raised by
///    `Radio::transmit` for a keyed interval; the radio configures DIO2 as the
///    RF switch (CPS on this KCT8103L revision), so firmware never drives
///    GPIO5 and DIO2 against each other;
/// 5. every Vext load pin becomes a floating input;
/// 6. only then Vext (GPIO36, **active LOW**) is driven LOW and given 5 ms to
///    settle.
///
/// Returns the RX-state holder and the CTX gate separately: the holder keeps
/// CSD/LDO/Vext alive, while the gate is moved into the radio and is the only
/// object that can raise the PA path.
///
/// GPIO46 is deliberately not touched: on this measured KCT8103L V4.3 board it
/// is not a FEM line (the probe drives it only for its revision-identify
/// sequence), so this build leaves the board-reserved pin alone.
#[cfg(feature = "board-heltec-v4")]
pub fn heltec_early_init() -> Result<(HeltecHold, FemTxGate), EspError> {
    // 1. Safe pre-power state: both control lines low while VFEM is off.
    let mut fem_csd = PinDriver::output(any_pin(gpio(Role::FemCsd)))?;
    fem_csd.set_low()?;
    let mut fem_ctx = PinDriver::output(any_pin(gpio(Role::FemCtx)))?;
    fem_ctx.set_low()?;

    // 2. VFEM up first, then let it settle before asserting CSD.
    let mut fem_ldo = PinDriver::output(any_pin(gpio(Role::FemLdo)))?;
    fem_ldo.set_high()?;
    FreeRtos::delay_ms(FEM_SETTLE_MS);

    // 3. CSD HIGH only now that the FEM is powered: LNA/chip enabled.
    fem_csd.set_high()?;

    // 4. CTX LOW last: RX path selected, PA path not keyed. The radio
    //    configures DIO2 as the RF switch (CPS) during its own init and only
    //    raises CTX for a keyed TX.
    fem_ctx.set_low()?;

    // 5. Quiesce every load BEFORE the rail comes up.
    for role in VEXT_LOADS {
        let pin = PinDriver::input(any_pin(gpio(role)), Pull::Floating)?;
        drop(pin); // leaves the pad a floating input
    }

    // 6. Enable Vext last. INPUT_OUTPUT so the same driver both drives the
    //    active-LOW enable and reads the pad back.
    let mut vext = PinDriver::input_output(any_pin(gpio(Role::VextEn)), Pull::Floating)?;
    vext.set_low()?;
    FreeRtos::delay_ms(VEXT_SETTLE_MS);
    let readback = vext.is_high();

    log::info!(
        "board: Heltec V4 {} {} — FEM up (VFEM/CSD high, CTX low → RX path; \
         radio owns CTX for TX), Vext enabled (gpio{}=LOW readback={})",
        BOARD.memory().map(|m| m.to_string()).unwrap_or_default(),
        BOARD.panel().map(|p| p.to_string()).unwrap_or_default(),
        gpio(Role::VextEn),
        if readback { "HIGH" } else { "LOW" },
    );

    Ok((
        HeltecHold {
            _fem_csd: fem_csd,
            _fem_ldo: fem_ldo,
            _vext: vext,
        },
        FemTxGate { ctx: fem_ctx },
    ))
}

/// Compare the build's declared PSRAM profile with what ESP-IDF actually
/// initialised.
///
/// The profile is the board table's declaration (`BoardProfile.psram`), so a
/// wrong `sdkconfig` overlay or the wrong memory part flashed is caught here,
/// before any driver is configured. Returns `Err` with the actual reading; the
/// caller logs it and refuses to continue.
#[cfg(feature = "board-heltec-v4")]
pub fn psram_matches_profile() -> Result<(u32, u32), String> {
    let declared = BOARD
        .profile()
        .psram
        .as_ref()
        .map(|psram| u32::from(psram.size_mb) * 1024 * 1024)
        .ok_or_else(|| "board profile declares no PSRAM".to_string())?;

    // SAFETY: plain IDF state queries; `esp_psram_get_size` returns 0 when
    // PSRAM was not initialised.
    let initialised = unsafe { esp_idf_svc::sys::esp_psram_is_initialized() };
    let actual = unsafe { esp_idf_svc::sys::esp_psram_get_size() } as u32;

    if !initialised || actual != declared {
        return Err(format!(
            "declared {} MB PSRAM ({}) but ESP-IDF initialised {} ({} bytes)",
            declared / (1024 * 1024),
            BOARD
                .profile()
                .psram
                .map(|p| format!("{:?}", p.mode))
                .unwrap_or_else(|| "none".to_string()),
            if initialised { "yes" } else { "no" },
            actual,
        ));
    }
    Ok((declared, actual))
}

// Linker symbols that describe this build's **external-memory seam** on the
// ESP32-S3.
//
// # Why these symbols matter (read before touching this block)
//
// The S3 has ONE 32 MB data-bus window for external memory —
// `SOC_EXTRAM_DATA_LOW..HIGH` = `0x3c000000..0x3e000000`
// (`components/soc/esp32s3/include/soc/soc.h:188-194`) — and the flash
// `.rodata` mapping (DROM) lives in that *same* window. The instruction
// window `0x42000000..` shares the same MMU *page indices*, not a separate
// one: `SOC_MMU_LINEAR_ADDR_MASK == 0x1ffffff` with both windows 32 MB wide
// (`components/soc/esp32s3/include/soc/ext_mem_defs.h:64-96`, and the
// `_Static_assert(SOC_MMU_IRAM0_LINEAR_ADDRESS_LOW ==
// SOC_MMU_DRAM0_LINEAR_ADDRESS_LOW)` at line 100).
//
// Consequences, all of which this build depends on:
//
// - `.flash.rodata` is placed not at the bottom of the window but at
//   `DROM_LOW + ALIGN_64K(SIZEOF(.flash.text))`, because the IROM pages own
//   the low end of the shared index space —
//   `components/esp_system/ld/esp32s3/sections.ld.in`'s
//   `.flash_rodata_dummy` ("Create an empty gap as big as .flash.text
//   section").
// - At runtime `esp_mmu_map_init` reserves exactly the same span
//   (`components/esp_mm/esp_mmu_map.c:129-186`) and then hands out PSRAM
//   from the **page immediately after the rodata mapping**. There is no
//   guard page: on this board the flash `.rodata` mapping and the PSRAM heap
//   are adjacent by construction.
//
// `.ext_ram.dummy` / `.ext_ram.bss` are the linker's copy of the same
// arithmetic, so `_ext_ram_bss_start` **is** this build's PSRAM base: the
// app carries no `#[link_section]` external-RAM statics, so
// `_ext_ram_bss_start == _ext_ram_bss_end` and the heap begins there.
//
// The *verdict* does not require that equality. A non-empty `.ext_ram.bss` is
// a supported placement, not a defect: `esp_psram.c` shifts the heap's virtual
// start past `_ext_ram_bss_end - _ext_ram_bss_start`
// (`CONFIG_SPIRAM_ALLOW_BSS_SEG_EXTERNAL_MEMORY`), leaving the seam address
// unchanged. Requiring emptiness as part of the base-agreement verdict is what
// made this diagnostic report `layout_ok=false` next to two identical base
// addresses — see `firmware_core::psram_seam`'s module doc, which also owns the
// host-tested verdict these symbols are fed into.
#[cfg(feature = "board-heltec-v4")]
extern "C" {
    static _instruction_reserved_start: u8;
    static _instruction_reserved_end: u8;
    static _rodata_reserved_start: u8;
    static _rodata_reserved_end: u8;
    static _ext_ram_bss_start: u8;
    static _ext_ram_bss_end: u8;
}

/// Bytes touched by each [`psram_seam_report`] probe: exactly one MMU page,
/// which is the page the seam sits on.
#[cfg(feature = "board-heltec-v4")]
const PSRAM_SEAM_PROBE_BYTES: usize = 0x10000;

/// Report — and actively exercise — the seam between the flash `.rodata`
/// mapping and the PSRAM heap, at a named boot `stage`.
///
/// # Why
///
/// `board-heltec-v4` boots an image whose flash `.rodata` mapping ends within
/// one page of the PSRAM heap's first byte (see the extern-block doc above),
/// and a Heltec V4 R2 has only 2 MB of PSRAM — so the window's low end is
/// shared, adjacent, and small. When something goes wrong *at* that seam the
/// symptom is a `Double exception` whose `EXCVADDR` is the seam address itself
/// (`0x3c4d0000` for a 33-page `.flash.text`; `0x3c4c0000` for a 32-page one —
/// the address is a property of the *build*, not of the board), and whose
/// register frame is the exception handler's rather than the faulting code's,
/// because the IDF double-exception vector prints the context it was entered
/// with. That dump is nearly uninterpretable.
///
/// This function makes the seam observable instead: it logs the linker's
/// numbers, then allocates one 64 KB page from the PSRAM heap and verifies a
/// pattern in it. On a boot with an empty PSRAM heap that allocation is the
/// pool's first block, i.e. the seam page itself, so a broken seam fails here
/// **by name** (or crashes immediately after the log line naming the stage)
/// rather than 30 ms later inside the UI.
///
/// # Contract
///
/// Diagnostic only: logs, never aborts, and always releases the probe block,
/// so it cannot change what the rest of the boot sees. Returns `true` when the
/// probe read back what it wrote (and when the linker's `_ext_ram_bss_start`
/// agrees with the expected `ALIGN_UP(rodata_reserved_end, 64K)` placement —
/// see `firmware_core::psram_seam`).
///
/// # Safety
///
/// `heap_caps_malloc`/`heap_caps_free` are IDF's plain allocator entry points;
/// the volatile accesses stay strictly inside the returned block.
#[cfg(feature = "board-heltec-v4")]
pub fn psram_seam_report(stage: &str) -> bool {
    let irom = (
        &raw const _instruction_reserved_start as usize,
        &raw const _instruction_reserved_end as usize,
    );
    let drom = (
        &raw const _rodata_reserved_start as usize,
        &raw const _rodata_reserved_end as usize,
    );
    let seam = &raw const _ext_ram_bss_start as usize;
    let seam_end = &raw const _ext_ram_bss_end as usize;

    // The linker's `.ext_ram.dummy` skip lands on
    // `ALIGN_UP(_rodata_reserved_end, 64K)`, and that is where the runtime MMU
    // allocator hands out its first PSRAM page: exactly the pair the verdict
    // compares. Every operand is also printed (see `SeamLayout::describe`).
    let layout = firmware_core::psram_seam::SeamLayout {
        linker_base: seam,
        linker_end: seam_end,
        expected_base:
            firmware_core::psram_seam::SeamLayout::expected_base_from_rodata_end(drom.1),
    };

    // SAFETY: see this function's `# Safety` section.
    let probe = unsafe {
        esp_idf_svc::sys::heap_caps_malloc(
            PSRAM_SEAM_PROBE_BYTES,
            esp_idf_svc::sys::MALLOC_CAP_SPIRAM,
        ) as *mut u32
    };

    let mut probe_ok = !probe.is_null();
    if !probe.is_null() {
        let words = PSRAM_SEAM_PROBE_BYTES / core::mem::size_of::<u32>();
        // SAFETY: `probe` is a live PSRAM block of exactly
        // `PSRAM_SEAM_PROBE_BYTES`; every access is inside it.
        unsafe {
            for i in 0..words {
                probe
                    .add(i)
                    .write_volatile(0xa5a5_0000 | (i as u32 & 0xffff));
            }
            for i in 0..words {
                if probe.add(i).read_volatile() != (0xa5a5_0000 | (i as u32 & 0xffff)) {
                    probe_ok = false;
                    break;
                }
            }
            esp_idf_svc::sys::heap_caps_free(probe.cast());
        }
    }

    let layout_ok = layout.layout_ok();
    log::info!(
        "psram seam[{stage}]: rodata_reserved=0x{drom_start:08x}..0x{drom_end:08x} \
         instruction_reserved=0x{irom_start:08x}..0x{irom_end:08x} \
         {layout} probe=0x{probe:08x}+0x{len:x} probe_ok={probe_ok} layout_ok={layout_ok}",
        drom_start = drom.0,
        drom_end = drom.1,
        irom_start = irom.0,
        irom_end = irom.1,
        layout = layout.describe(),
        probe = probe as usize,
        len = PSRAM_SEAM_PROBE_BYTES,
    );
    if !probe_ok {
        log::error!(
            "psram seam[{stage}]: PSRAM page probe FAILED — the PSRAM heap's first page \
             (the flash-.rodata-mapping/PSRAM seam) is not usable",
        );
    }
    // Names exactly the pair that disagreed (see `SeamDefect::description`), so
    // a `false` verdict can never be printed next to only-matching numbers.
    if let Some(defect) = layout.defect() {
        log::error!("psram seam[{stage}]: {}", defect.description());
    }
    probe_ok && layout_ok
}

// ── Compile-time checks ──────────────────────────────────────────────────────

/// Compile-time proof that [`BOARD`]'s table claims **every** role in
/// [`BOUND_ROLES`] and gives each a **distinct** GPIO.
///
/// A role missing from the table, or two bound roles sharing one pin, fails
/// this build rather than a boot. This is the "exhaustively checked rather than
/// maintained by eye" form of ADR-0016 D3's unavoidable table-to-hardware
/// step: the translation itself is `AnyIOPin::steal`, and this block is what
/// makes the role set it is applied to a checked whole.
const _: () = {
    #[cfg(not(feature = "board-heltec-v4"))]
    match BOARD {
        BoardVariant::TDeckPlus => {}
        _ => panic!("the default board target must remain the T-Deck Plus"),
    }

    #[cfg(feature = "board-heltec-v4")]
    match BOARD {
        BoardVariant::HeltecV4 {
            memory: MemoryVariant::R2,
            panel: PanelVariant::TftKit,
        } => {}
        _ => panic!("the board-heltec-v4 feature must select the measured V4 R2 TFT kit"),
    }

    // The Heltec build's TX pair must be VALID: the exact FEM/mode pair the
    // radio receives (`TX_PATH`) must accept the drive programmed by
    // `SetTxParams` (`RADIO_POWER_DBM`). This catches the case where the mode
    // and the programmed drive disagree (e.g. `RxOnly`, or a future edit that
    // lowers/raises the drive out of the PA clamp).
    //
    // The clamp must ALSO be real: requesting the board's desired *antenna*
    // power directly at the radio has to be refused. Those are two different
    // functions — `radio_dbm_for_antenna` subtracts the FEM gain, while
    // `checked_radio_dbm` validates a radio drive — and this pair of checks is
    // what stops them collapsing into one accepting everything. 22 dBm into
    // the KCT8103L PA path is the documented way to destroy the front end.
    #[cfg(feature = "board-heltec-v4")]
    match TX_PATH {
        crate::radio::TxPath::Fem { kind, mode } => {
            match firmware_core::board::checked_radio_dbm(RADIO_POWER_DBM, kind, mode) {
                Ok(accepted) if accepted == RADIO_POWER_DBM => {}
                _ => panic!(
                    "the Heltec V4 TX path must accept the PA-safe drive programmed by SetTxParams"
                ),
            }
            match firmware_core::board::checked_radio_dbm(
                BOARD.profile().antenna_power_dbm,
                kind,
                mode,
            ) {
                Err(_) => {}
                Ok(_) => panic!(
                    "the Heltec V4 radio clamp is not in force: the antenna power was accepted as a radio drive"
                ),
            }
        }
        crate::radio::TxPath::Direct => {
            panic!("the Heltec V4 must route TX through the FEM permission check")
        }
    }

    let mut i = 0;
    while i < BOUND_ROLES.len() {
        let a = match role_gpio(BOUND_ROLES[i]) {
            Some(gpio) => gpio,
            None => panic!("a role this firmware binds has no claim in the board table"),
        };
        let mut j = i + 1;
        while j < BOUND_ROLES.len() {
            let b = match role_gpio(BOUND_ROLES[j]) {
                Some(gpio) => gpio,
                None => panic!("a role this firmware binds has no claim in the board table"),
            };
            if a == b {
                panic!("two roles this firmware binds resolve to the same GPIO");
            }
            j += 1;
        }
        i += 1;
    }
};
