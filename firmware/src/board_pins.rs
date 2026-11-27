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

use esp_idf_hal::adc::{ADCCH3, ADCU1};
use esp_idf_hal::gpio::{ADCPin, AnyIOPin, Input, Output, Pin, PinDriver, PinId, Pull};
use esp_idf_hal::sys::EspError;
use firmware_core::board::{BoardVariant, FemKind, Role};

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
pub const BOARD: BoardVariant = BoardVariant::TDeckPlus;

/// Runtime-detected FEM part for [`BOARD`].
///
/// The T-Deck Plus has no external front end, so every FEM-gated claim is
/// inactive and `Role` lookups are FEM-independent. Slice (d) replaces this
/// with the detected [`FemKind`] once a board that has one is selected; keeping
/// it a named constant (rather than inlining `FemKind::Unknown` at the call
/// site) is what keeps that a one-line change.
pub const FEM: FemKind = FemKind::Unknown;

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
/// `firmware-core::board` records (`Role::BatteryAdc`, `Kind::Analog`) and is
/// what `battery.rs` has always asserted via `ADCCH3`.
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
#[cfg(feature = "diagnostics")]
pub fn spi_probe() -> Result<PinDriver<'static, Output>, EspError> {
    PinDriver::output(any_pin(SPI_PROBE_GPIO))
}

/// See [`spi_probe`]: the one pin the board table reserves and the firmware
/// still binds.
#[cfg(feature = "diagnostics")]
const SPI_PROBE_GPIO: u8 = 39;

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
    match BOARD {
        BoardVariant::TDeckPlus => {}
        _ => panic!("the default board target must remain the T-Deck Plus"),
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
