// SPDX-License-Identifier: GPL-3.0-only
//! SX1262 LoRa driver — locked MeshCadet preset.
//!
//! Implements a minimal synchronous SPI command driver for the SX1262 as
//! fitted on the LilyGo T-Deck Plus.  Uses esp-idf-hal SPI directly rather
//! than an async LoRa-phy stack, matching the single-task polling model of
//! the MeshCore dispatcher loop.
//!
//! # Locked preset (MeshCore v1.15 + v1.18.0 interop)
//!
//! No version detection or negotiation is required: MeshCadet's on-air port
//! stays valid against MeshCore v1.18.0 (released 2026-10-15) — framing,
//! header, wire constants, payload/route-type values, advert format and ACK
//! hash contract are byte-identical between v1.17.1 and v1.18.0 — and
//! MeshCadet's ACK codec is prefix-compatible with both v1.15 and v1.16+
//! peers (see `compute_ack_hash` in `protocol/src/codec.rs`). v1.18.0 adds
//! the `TXT_TYPE_CLI_COMMAND` = 3 text subtype, which reuses the existing
//! TXT_MSG encoding; nothing here needed to change for the v1.18.0 bump.
//! `FIRMWARE_VER_CODE` is not evidence of on-air currency: it versions the
//! companion host-link frames sent over USB/BLE (14 in v1.18.0, 13 in
//! v1.17.x), which MeshCadet does not speak. One exception is under active
//! verification, not yet resolved by inspection: v1.16 changed its OWN
//! default LoRa preamble length (see the `Preamble` row and
//! [`PREAMBLE_LEN`]'s doc comment); v1.17 and v1.18.0 do **not** further
//! change `preambleLengthForSF(sf)` (still `sf<=8 ? 32 : 16`), so this
//! remains the same open question against v1.16, v1.17 and v1.18.0 nodes
//! alike. Upstream's RX path sets no minimum preamble-detection length, so
//! source inspection cannot settle it. MeshCadet has not adopted that change
//! pending an on-air bench measurement.
//! | Parameter | Value |
//! |-----------|-------|
//! | Frequency | 910.525 MHz |
//! | Bandwidth | 62.5 kHz |
//! | Spreading Factor | 7 |
//! | Coding Rate | 4/5 |
//! | TX Power | +22 dBm (SX1262 HP PA) |
//! | Preamble | 8 symbols |
//! | Sync Word | 0x1424 (LoRa private network) |
//! | Path hash size | 2 bytes |
//! | Header mode | Explicit |
//! | CRC | On |
//!
//! # T-Deck Plus SX1262 pin mapping
//! Verified against LilyGo `examples/UnitTest/utilities.h` (Xinyuan-LilyGO/T-Deck).
//!
//! The list below is *documentation*: the numbers are **not** duplicated in this
//! module any more. Each line's single source of truth is the T-Deck Plus claim
//! table in `firmware_core::board` (`T_DECK_PLUS_CLAIMS`), bound to hardware by
//! `crate::board_pins` — see ADR-0016 D3 slice (c).
//! ```text
//! BOARD_POWERON → GPIO 10   (master peripheral rail; drive HIGH before SPI)
//! SPI SCK   → GPIO 40       (BOARD_SPI_SCK,   Role::RadioSck,  shared with LCD)
//! SPI MISO  → GPIO 38       (BOARD_SPI_MISO,  Role::RadioMiso, shared with LCD)
//! SPI MOSI  → GPIO 41       (BOARD_SPI_MOSI,  Role::RadioMosi, shared with LCD)
//! SPI CS    → GPIO 9        (RADIO_CS_PIN,    Role::RadioCs)
//! RESET     → GPIO 17       (RADIO_RST_PIN,   Role::RadioRst)
//! BUSY      → GPIO 13       (RADIO_BUSY_PIN,  Role::RadioBusy)
//! DIO1/IRQ  → GPIO 45       (RADIO_DIO1_PIN,  Role::RadioDio1 — an S3 boot strap)
//! ```
//! The SX1262 reference clock is a TCXO powered from DIO3 — the LilyGo UnitTest
//! brings the radio up via RadioLib `begin()`, whose default `tcxoVoltage` is
//! 1.6 V; the driver must therefore issue SetDIO3AsTcxoCtrl before XOSC.
//!
//! Source references: SX1262 datasheet rev 2.1 (Semtech), MeshCore
//! `src/helpers/SX126XLT.cpp` @ dee3e26a.

#[cfg(feature = "board-heltec-v4")]
use crate::board_pins::FemTxGate;
use core::sync::atomic::{AtomicBool, Ordering};
use esp_idf_hal::{
    delay::{FreeRtos, TickType},
    gpio::{Input, InterruptType, Output, PinDriver},
    spi::{SpiDeviceDriver, SpiDriver},
    sys::EspError,
    task::notification::Notification,
};
use firmware_core::board::TcxoVoltage;
#[cfg(feature = "board-heltec-v4")]
use firmware_core::board::{checked_radio_dbm, FemKind, FemMode, RadioClampError};
use firmware_core::radio_wait::{
    ArmOnceState, Dio1Wait, Dio1WaitKind, Dio1WaitOutcome, InterruptAction,
};
use std::sync::Arc;

// ── Pin assignments ───────────────────────────────────────────────────────────

// This driver holds no pin numbers and no pin constants. The SX1262's wiring is
// a board fact, so it lives in `firmware_core::board`'s T-Deck Plus claim table
// (`Role::RadioSck`/`RadioMosi`/`RadioMiso`/`RadioCs`/`RadioRst`/`RadioBusy`/
// `RadioDio1`, sourced from LilyGo `examples/UnitTest/utilities.h`) and is bound
// to hardware by `crate::board_pins`. `Radio::init` receives the RST/BUSY/DIO1
// pin drivers and the SPI device as arguments, exactly as before; what changed
// (ADR-0016 D3 slice (c)) is that this module no longer restates the numbers.

// ── Preset constants ──────────────────────────────────────────────────────────

/// RF frequency register word for 910.525 MHz.
///
/// Formula: freq_word = round(freq_hz × 2²⁵ / 32_000_000)
/// = round(910_525_000 × 33_554_432 / 32_000_000) = 954_754_662  (0x38E8_6666)
pub const FREQ_WORD: u32 = 0x38E8_6666;

/// Bandwidth: 62.5 kHz → SX1262 register code 0x03.
///
/// DS_SX1261-2 V2.1, Table 13-47 (LoRa ModParam2 BW): 0x03 = 62.5 kHz,
/// 0x04 = 125 kHz. The deployed MeshCore mesh runs 62.5 kHz; an earlier
/// value of 0x04 put the radio off-bandwidth (125 kHz) and broke RF interop.
pub const BW_CODE: u8 = 0x03;
/// Spreading Factor: SF7.
pub const SF_CODE: u8 = 7;
/// Coding Rate: CR 4/5 → SX1262 register code 0x01.
pub const CR_CODE: u8 = 0x01;
/// Low Data Rate Optimize: disabled (symbol time < 16 ms at SF7/62.5 kHz).
pub const LDRO_CODE: u8 = 0x00;

/// Preamble length (symbols).
///
/// 8 matches v1.15 stock nodes, which never call `setPreambleLength` and so
/// inherit RadioLib's SX1262 default of 8. v1.16's `RadioLibWrappers::begin()`
/// changed ITS OWN default to `preambleLengthForSF(sf) = sf<=8 ? 32 : 16`
/// (32 at MeshCadet's locked SF7) — undocumented outside that radio wrapper,
/// present in no spec doc. v1.17.1 and v1.18.0 do **not** touch
/// `preambleLengthForSF` (verified 2026-10-22 against the
/// `companion-v1.17.1` and `companion-v1.18.0` tags: byte-identical) — the
/// same 8-vs-32 question carries forward unchanged, not widened, against
/// v1.17 and v1.18.0 nodes. Whether 8 and 32 are mutually receivable is a
/// physical-layer question this constant cannot answer by inspection;
/// upstream's RX path sets no minimum preamble-detection length, and it is
/// pinned at 8 pending an on-air bench measurement against stock v1.15,
/// v1.16, v1.17, *and* v1.18.0 nodes (maintainer-owned bench work; see
/// `docs/adr/0001-charter.md` Amendment (2026-07-25) §a). Do not change this
/// value without recording that measurement.
pub const PREAMBLE_LEN: u16 = 8;
/// LoRa private-network sync word, hi/lo register bytes.
///
/// MeshCore v1.15 stock nodes bring the radio up via RadioLib in
/// `src/helpers/radiolib/CustomSX1262.h` `std_init()`:
/// `begin(..., RADIOLIB_SX126X_SYNC_WORD_PRIVATE, ...)`. In RadioLib that symbol
/// is the 1-byte value `0x12` (`SX126x_registers.h`); `SX126x::setSyncWord`
/// (`SX126x_config.cpp`) expands it with the default control bits `0x44` into the
/// two bytes written at `REG_LORA_SYNC_WORD` (0x0740/0x0741):
///   data[0] = (0x12 & 0xF0) | ((0x44 & 0xF0) >> 4) = 0x14
///   data[1] = ((0x12 & 0x0F) << 4) | (0x44 & 0x0F) = 0x24
/// → register word 0x1424. The earlier 0x3444 is RadioLib's *public* word (0x34);
/// the SX1262 matches the LoRa sync word in hardware during demod, so a stock
/// MeshCore node's packets were filtered at the PHY before RxDone/CrcErr could
/// fire — the exact "zero RX, not even a CRC error" symptom.
pub const SYNC_WORD_HI: u8 = 0x14;
pub const SYNC_WORD_LO: u8 = 0x24;

/// PA config for +22 dBm on SX1262 HP PA path.
pub const PA_DUTY_CYCLE: u8 = 0x04;
pub const PA_HP_MAX: u8 = 0x07;
/// The SX1262 drive this build programs with `SetTxParams`, in dBm.
///
/// This is **not** the board's antenna power. On the T-Deck (direct path, no
/// FEM) the two happen to be equal: 22 dBm. On the Heltec it is **9 dBm** —
/// `radio_dbm_for_antenna(22, Kct8103L, Pa22)` — and the FEM's 13 dB PA gain
/// (a figure not cited to a datasheet in this tree) supplies the rest of the
/// nominal 22 dBm antenna output, which has not been bench-measured on this
/// unit. Writing the 22 dBm antenna figure here on that board is the
/// documented way to destroy the PA input; `checked_radio_dbm` refuses it
/// before any SPI and `board_pins` rejects it at compile time.
pub const TX_POWER_DBM: u8 = crate::board_pins::RADIO_POWER_DBM;
/// `SetTxParams` power code, in dBm (1 dBm per LSB: 22 = 0x16, 9 = 0x09).
pub const TX_POWER: u8 = TX_POWER_DBM;
/// Ramp time: 200 µs (code 0x04).
pub const RAMP_TIME: u8 = 0x04;

/// `SetTx` timeout unit: 15.625 µs per step (DS_SX1261-2 V2.1 §13.1.4), i.e.
/// 64 steps per millisecond.
const SET_TX_TIMEOUT_STEPS_PER_MS: u32 = 64;

/// Largest finite `SetTx` timeout the driver will ever program, in 15.625 µs
/// steps.
///
/// `SetTx`'s timeout field is three bytes wide (`timeout(23:0)`); the datasheet
/// documents `0x000000` as "timeout disable, Tx single mode" and every other
/// value as an active timeout that returns the radio to STBY_RC on end-of-count,
/// with a 262 s maximum (DS_SX1261-2 V2.1 §13.1.4, Table 13-7). The clamp stops
/// one step short of all-ones anyway: `0xFFFFFF` is the sentinel the
/// neighbouring `SetRx` field uses for *continuous* mode, so avoiding it removes
/// any doubt about which field a value that large belongs to. The derivation
/// below cannot exceed ≈134 400 steps (≈2100 ms) at this preset, so the clamp is
/// unreachable in production — it exists only so the arithmetic can never land
/// on a value that disables the timeout it is there to set.
const SET_TX_TIMEOUT_MAX_STEPS: u32 = 0xFF_FFFE;

/// Fixed slack, in ms, added to the analytic airtime for BOTH the host-side
/// DIO1 deadline and the radio-level hardware TX timeout budget — one constant
/// so the two derivations cannot silently drift apart.
const TX_SLACK_MS: u32 = 500;

// ── SX1262 opcodes ────────────────────────────────────────────────────────────

const CMD_SET_STANDBY: u8 = 0x80;
const CMD_SET_PACKET_TYPE: u8 = 0x8A;
const CMD_SET_RF_FREQUENCY: u8 = 0x86;
const CMD_SET_PA_CONFIG: u8 = 0x95;
const CMD_SET_TX_PARAMS: u8 = 0x8E;
const CMD_SET_MODULATION_PARAMS: u8 = 0x8B;
const CMD_SET_PACKET_PARAMS: u8 = 0x8C;
const CMD_WRITE_REGISTER: u8 = 0x0D;
const CMD_SET_DIO_IRQ_PARAMS: u8 = 0x08;
const CMD_CLEAR_IRQ_STATUS: u8 = 0x02;
const CMD_GET_IRQ_STATUS: u8 = 0x12;
const CMD_WRITE_BUFFER: u8 = 0x0E;
const CMD_READ_BUFFER: u8 = 0x1E;
const CMD_GET_RX_BUFFER_STATUS: u8 = 0x13;
const CMD_GET_PACKET_STATUS: u8 = 0x14;
const CMD_SET_RX: u8 = 0x82;
const CMD_SET_TX: u8 = 0x83;
const CMD_SET_CAD: u8 = 0xC5;
const CMD_SET_CAD_PARAMS: u8 = 0x88;
#[allow(dead_code)]
const CMD_RESET: u8 = 0x00; // Not an SPI command; handled via GPIO
const CMD_CALIBRATE: u8 = 0x89;
const CMD_SET_DIO3_AS_TCXO_CTRL: u8 = 0x97;
const CMD_SET_DIO2_AS_RF_SWITCH_CTRL: u8 = 0x9D;
const CMD_SET_REGULATOR_MODE: u8 = 0x96;
const CMD_CALIBRATE_IMAGE: u8 = 0x98;
const CMD_READ_REGISTER: u8 = 0x1D;

// ── Standby / TCXO constants (SX1262 datasheet rev 2.1, Semtech) ───────────────

/// SetStandby config byte: 0x00 = STDBY_RC (internal RC), 0x01 = STDBY_XOSC.
const STDBY_RC: u8 = 0x00;
const STDBY_XOSC: u8 = 0x01;

/// SetDIO3AsTcxoCtrl tcxoVoltage code (DS Table 13-35): 0x00 = 1.6 V.
/// The T-Deck Plus SX1262 reference is a DIO3-powered TCXO; the LilyGo UnitTest
/// relies on RadioLib `begin()`'s default `tcxoVoltage` of 1.6 V.
pub const TCXO_CTRL_1_6V: u8 = 0x00;
/// SetDIO3AsTcxoCtrl code 0x02 = 1.8 V. The Heltec V4 (V4.3) TCXO is 1.8 V
/// (owner-measured, and corroborated by upstream Heltec/ESPHome board notes).
pub const TCXO_CTRL_1_8V: u8 = 0x02;

/// Map the board's declared TCXO supply to the radio's control byte.
pub const fn tcxo_ctrl_byte(voltage: TcxoVoltage) -> u8 {
    match voltage {
        TcxoVoltage::V1_6 => TCXO_CTRL_1_6V,
        TcxoVoltage::V1_8 => TCXO_CTRL_1_8V,
    }
}

/// TCXO startup timeout in 15.625 µs steps. 5000 µs / 15.625 µs = 320 = 0x000140,
/// matching RadioLib SX126x::setTCXO's default 5000 µs delay.
const TCXO_TIMEOUT_STEPS: u32 = 320;

/// Calibrate parameter (DS Table 13-30): 0x7F = recalibrate all blocks. Required
/// after changing the reference clock to the TCXO.
const CALIBRATE_ALL: u8 = 0x7F;

/// SetRegulatorMode data byte (DS Table 13-21): 0x00 = LDO (reset default),
/// 0x01 = DC-DC + LDO. Stock RadioLib `SX126x::modSetup()` issues this right
/// after the post-reset `Calibrate(0x7F)` (`SX126x_commands.cpp` `setRegulatorMode`,
/// called from `modSetup` via `setRegulatorDCDC()` since MeshCore's
/// `CustomSX1262::std_init()` never passes `useRegulatorLDO = true`). The T-Deck
/// Plus SX1262 is DC-DC capable; leaving the reset-default LDO-only regulation
/// in place wastes power and — per DS §9.1 — increases current-limited PA droop
/// under TX load versus the DC-DC-assisted path stock nodes run.
const REGULATOR_DCDC: u8 = 0x01;

/// CalibrateImage frequency-band bytes for the 902–928 MHz band (DS Table 13-75 /
/// RadioLib `RADIOLIB_SX126X_CAL_IMG_902_MHZ_{1,2}`), which covers the locked
/// 910.525 MHz preset. Must be issued after `SetRfFrequency` (DS §13.4.11): it
/// tunes image-rejection calibration for the actual RF band in use, distinct
/// from the wideband `Calibrate(0x7F)` already run once in `configure_tcxo`
/// after the reference-clock switch.
const CAL_IMAGE_902MHZ_1: u8 = 0xE1;
const CAL_IMAGE_902MHZ_2: u8 = 0xE9;

/// TX-clamp antenna-mismatch erratum register (DS_SX1261-2 V2.1 Chapter 15,
/// §15.2 "Better Resistance of the SX1262 to Antenna Mismatch"): bits [4:1] of
/// register 0x08D8 must be set to force the PA clamping threshold higher,
/// preventing the TX PA from folding back its output under antenna mismatch.
/// Mirrors RadioLib `SX126x::fixPaClamping()` (`SX126x.cpp`): read-modify-write
/// with `clampConfig |= 0x1E`, preserving the other register bits.
const REG_TX_CLAMP_CONFIG: u16 = 0x08D8;
const TX_CLAMP_CONFIG_MASK: u8 = 0x1E;

/// SetDIO2AsRfSwitchCtrl data byte (DS_SX1261-2 V2.1 §13.3.5 / Table 13-25):
/// 0x00 = DIO2 acts as a normal IRQ line; 0x01 = DIO2 drives the *external RF
/// switch*, auto-toggling with the radio's TX/RX state (HIGH in TX → PA path,
/// LOW in RX → LNA path; the SX1262 sequences it internally).
///
/// The T-Deck Plus wires the SX1262's DIO2 to its external antenna SPDT switch:
/// `examples/UnitTest/utilities.h` defines *no* RXEN/TXEN/LNA-enable GPIO, and
/// stock bring-up (RadioLib `SX126x::begin()`, T-Deck `LoRaWAN_Starter.ino`)
/// unconditionally calls `setDio2AsRfSwitch(true)` → this opcode with 0x01.
/// Left at the reset default (0x00 = IRQ), DIO2 sits low, so the external switch
/// stays on its default (PA/TX) leg: TX radiates fine but the LNA/RX leg is never
/// connected and the PHY hears nothing — the exact "0 RxDone / 0 CrcErr" symptom.
///
/// The Heltec V4.3 KCT8103L uses the same command for a different line: CTX is
/// GPIO5 (driven by [`crate::board_pins::FemTxGate`]) and **DIO2 drives CPS**,
/// the RF path select. So TX needs both CTX=1 and CPS=1, and RX needs CTX=0 with
/// CPS=0 — exactly what this hardware RF-switch control produces (`HIGH` in TX,
/// `LOW` in RX). Nothing else in this firmware claims DIO2: it is an SX1262 pad,
/// not an ESP32 GPIO, and the only GPIO-side FEM claims on this part are
/// `FemCsd` (GPIO2), `FemLdo` (GPIO7) and `FemCtx` (GPIO5). On a GC1109 the
/// same pad is CTX instead, which is why the board table gates `FemCps` to
/// GC1109 only and reserves GPIO46 on the KCT8103L.
const DIO2_AS_RF_SWITCH: u8 = 0x01;

/// SX1262 LoRa sync word register address (two bytes at 0x0740–0x0741).
const REG_LORA_SYNC_WORD: u16 = 0x0740;

// ── IRQ bit masks ─────────────────────────────────────────────────────────────

pub const IRQ_TX_DONE: u16 = 1 << 0;
pub const IRQ_RX_DONE: u16 = 1 << 1;
pub const IRQ_CRC_ERR: u16 = 1 << 6;
pub const IRQ_CAD_DONE: u16 = 1 << 7;
pub const IRQ_CAD_DETECTED: u16 = 1 << 8;

// ── DIO1 wait ──────────────────────────────────────────────────────────────────

/// Interrupt/notification-driven [`Dio1Wait`] — the production implementation.
///
/// # Why level-triggered, not edge-triggered
///
/// The SX1262's DIO1 line is a LATCH, not a pulse: it goes high the instant
/// any enabled IRQ (TxDone / RxDone / CrcErr / CadDone / CadDetected) fires
/// and STAYS high until `ClearIrqStatus` is issued (DS_SX1261-2 V2.1
/// §13.3.1). This wait arms `InterruptType::HighLevel`, a *level*-triggered
/// GPIO interrupt that the ESP32 GPIO matrix continuously re-evaluates
/// against the live pin state — arming it AFTER DIO1 has already gone high
/// still fires immediately, because the hardware condition it checks is
/// "is the pin high right now", not "did the pin just transition". An
/// edge-triggered interrupt (`PosEdge`) would need a fresh low→high
/// transition after arming, which is exactly the re-arm race this wait
/// exists to close: "can an edge arrive between clearing the IRQ and
/// re-arming the wait" (the correctness question this design must answer
/// explicitly). With `HighLevel`, the answer is: it
/// cannot matter, because arming after the fact still observes the latched
/// level. The `is_high()` check in [`GpioDio1Wait::wait_high`] below is
/// therefore NOT required for correctness — it is kept purely as a fast
/// path that skips the ISR round trip when the answer is already known, and
/// (under the arm-once policy below) skips the re-enable too.
///
/// # Arm-once, never arm-per-wait
///
/// The pin interrupt is armed **exactly once**: `set_interrupt_type` +
/// `enable_interrupt`, performed by the state machine on the first *blocking*
/// `wait_high`. It is never armed again.
///
/// This is a correctness requirement, not a micro-optimisation.
/// `esp-idf-hal`'s `PinDriver::enable_interrupt` re-enters ESP-IDF's GPIO ISR
/// service / handler-registration path, which can log; ESP-IDF's logger
/// shares the newlib stdout recursive mutex with the application logger
/// (`serial_console::locked_vprintf` and `EspStdout`). Arming per wait put
/// that path on the continuous-RX hot path, so a per-poll driver log could
/// collide with an ordinary UI `log::info!`; on the Heltec V4 it did, and
/// both cores ended up spinning in `xPortEnterCriticalTimeout` until the
/// interrupt WDT fired on both. The arm-once policy removes every per-poll
/// call into that path.
///
/// # When the one arm happens — after UART1, not in `Radio::init`
///
/// The arm is **lazy**, and that deferral is load-bearing: installing the GPIO
/// ISR service takes a non-shared, level-triggered `LOWMED` (`ESP_INTR_FLAG_*
/// levels 1–3`) CPU interrupt line, and core 0 has only 11 of them
/// (`firmware_core::interrupt_budget` transcribes ESP-IDF v5.2.2's table for
/// the ESP32-S3). By the time `Radio::init` runs, 9 are already in use: five
/// by IDF startup (esp_timer, task WDT, brownout, cross-core, systick) and four
/// by this firmware (USB-Serial-JTAG, SPI2 and I2C on both boards, plus SPI3 on
/// the Heltec / the I2S buzzer's GDMA channel on the T-Deck). The GNSS UART1
/// driver installed a few steps later in `main::run` needs the last one.
///
/// Arming in [`GpioDio1Wait::new`] (which is what this type did between
/// `dba0b45` and this fix) took that line first, and UART1 then failed with
/// `No free interrupt inputs for UART1 interrupt (flags 0xE)` → fatal
/// `ESP_ERR_NOT_FOUND` at boot. Arming on the first wait restores the ordering
/// the wait always had before the arm-once work (first wait is well after
/// UART1 init) **without** reintroducing a registration per wait: the state
/// machine makes it exactly once, and a failure is permanent and logged once.
/// [`GpioDio1Wait::arm`] documents the call itself; the budget ledger and the
/// per-board headroom live in `firmware_core::interrupt_budget`.
///
/// Re-arming after a fire is still required, because `esp-idf-hal`'s ISR
/// entry point calls `gpio_intr_disable` on EVERY fire before invoking the
/// subscribed callback (`handle_isr`). The ISR closure below therefore sets
/// [`GpioDio1Wait::fired`]; before the next blocking wait, `wait_high` flips
/// the pin's interrupt-enable bit back on with the register-level
/// `gpio_intr_enable` — one call per actual assertion, never per wait, and
/// no handler re-registration, allocation or logging. The decision is
/// [`ArmOnceState`]'s (host-tested in `firmware_core::radio_wait`): ordinary
/// waits, including every timeout in the waiting-for-a-packet steady state,
/// take [`InterruptAction::Block`] and make no GPIO/ISR call at all. A failed
/// one-time arm, or a failed re-enable, selects the bounded spin-poll for
/// every subsequent wait (see "Fallback") and logs that transition exactly
/// once.
///
/// # Lost-wakeup semantics of the ISR → task signal
///
/// The ISR (`subscribe_nonstatic`'s closure) signals this task with a raw
/// FreeRTOS task notification (`esp_idf_hal::task::notification::
/// Notification`), which is a one-word-per-task, sticky "has this task been
/// notified since its last wait" state (`eNotified` internally) — NOT a
/// queue and NOT a plain boolean read racily by two sides. `Notifier::
/// notify_and_yield` calls `xTaskGenericNotifyFromISR` with `eSetBits`,
/// which ORs a bit into that state UNCONDITIONALLY, whether or not this task
/// is currently blocked in `Notification::wait`. If the ISR fires between
/// one `wait_high` call returning and the next one being called (e.g. the
/// gap between `try_receive` polls), the notification is not dropped: the
/// very next `Notification::wait` call sees the already-set state and
/// returns immediately instead of blocking for the full timeout. This is
/// the same primitive `esp-idf-hal`'s own async `PinDriver::wait_for` is
/// built on; it is not used directly here because it requires an async
/// executor, which this synchronous dispatcher loop does not run, and every
/// call site here needs an explicit millisecond deadline (TX timeout, RX
/// poll cadence, CAD timeout) that the synchronous `Notification::wait(
/// ticks)` gives directly.
///
/// # Postcondition — a wake is a hint, not a snapshot of the line
///
/// Because the notification above is sticky, a call to `Notification::wait`
/// can return due to a notification left over from an EARLIER,
/// already-serviced-and-cleared DIO1 assertion — one whose line has since
/// gone low again. [`GpioDio1Wait::wait_high`] therefore never treats
/// a wake as proof by itself: every wake, genuine or stale, is followed by
/// re-reading `is_high()` before reporting `Asserted`, and a stale wake
/// (line still low) loops back and keeps waiting out the *remaining*
/// deadline rather than returning early. This is the invariant every call
/// site depends on: **`Asserted` ⇒ DIO1 is asserted right now.**
///
/// # Timeout path
///
/// On timeout, [`GpioDio1Wait::wait_high`] deliberately LEAVES the interrupt
/// armed and returns [`Dio1WaitOutcome::TimedOut`]. Disarming would mean a
/// handler re-registration (`enable_interrupt`) on the next wait, i.e. the
/// per-poll path this type exists to remove. Leaving a level-triggered
/// interrupt armed with no one waiting is bounded and cheap: it fires at most
/// once per assertion, self-disables in `handle_isr`, sets the sticky
/// notification/`fired` latch, and is only re-enabled by the next blocking
/// wait. A caller that times out (`try_receive`'s per-poll cadence,
/// `channel_activity_detection`'s 20 ms CAD window) simply calls `wait_high`
/// again, and that next call is a no-op driver-wise unless a fire happened in
/// between.
///
/// # Fallback
///
/// If the one-time arm fails (`set_interrupt_type`/
/// `enable_interrupt` return an `EspError` — e.g. the ISR service is out of
/// slots), or a per-fire `gpio_intr_enable` fails, this falls back to the
/// exact bounded spin-poll the driver used before the interrupt work: check
/// the line, sleep 1 ms, honour the absolute deadline. That is strictly
/// safer than an interrupt path that may have missed a wakeup. The failure
/// is logged once at the transition (on the first blocking wait, or at the
/// failed re-enable); it is never logged per wait, because the fallback itself
/// is the steady state from then on.
///
/// # Task affinity
///
/// `Notification::new()` captures `task::current()` at construction time —
/// the notification it creates may only ever be waited on from that same
/// FreeRTOS task. `GpioDio1Wait` is constructed once, in `Radio::init`, and
/// `Radio` is used exclusively from the dispatcher task for its entire
/// lifetime (ADR-0012: radio stays on the dispatcher task/core 0; only UI
/// moved to its own task), so this invariant holds by construction.
struct GpioDio1Wait<'d> {
    dio1: PinDriver<'d, Input>,
    notification: Notification,
    /// Set by the ISR closure before it signals `notification`. `esp-idf-hal`'s
    /// ISR entry point disables the pin interrupt on every fire, so this
    /// records "the hardware interrupt is off; flip it back on before the
    /// next block". It is the only per-fire driver work the wait does — never
    /// per wait. `Arc<AtomicBool>` because the closure lives in `PinDriver`'s
    /// ISR registration while the task reads it here.
    fired: Arc<AtomicBool>,
    /// Arm-once decision state — see `firmware_core::radio_wait::ArmOnceState`
    /// and this type's "Arm-once" doc. Lives in `firmware-core` so its
    /// decisions are host-tested; this struct drives it at runtime.
    arm: ArmOnceState,
}

impl<'d> GpioDio1Wait<'d> {
    fn new(mut dio1: PinDriver<'d, Input>) -> Result<Self, RadioError> {
        let notification = Notification::new();
        let notifier = notification.notifier();
        let fired = Arc::new(AtomicBool::new(false));
        let fired_in_isr = Arc::clone(&fired);
        // SAFETY: `notifier` is an `Arc<Notifier>` that must not outlive the
        // task that created its `Notification` (see `Notifier::notify`'s own
        // safety doc). That task is the dispatcher task, which owns `Radio`
        // (and therefore this `GpioDio1Wait`, and therefore `notification`,
        // whose `Notifier` this closure holds a clone of) for the process's
        // entire lifetime — the task never exits while this closure could
        // still be invoked. The closure runs in ISR context and calls
        // nothing beyond an atomic store and `Notifier::notify_and_yield`,
        // which is documented ISR-safe (it is exactly the primitive
        // `esp-idf-hal`'s own ISR-to-async-waker bridge uses).
        unsafe {
            dio1.subscribe_nonstatic(move || {
                // Store BEFORE signalling: by the time the task observes the
                // notification, the interrupt-enable bit this latch asks us
                // to restore is known to be off (`handle_isr` disables it
                // before calling this closure).
                fired_in_isr.store(true, Ordering::Release);
                // eSetBits, not eSetValueWithOverwrite — see this type's doc
                // "Lost-wakeup semantics" for why a notification fired here
                // can never be lost even if no one is waiting yet.
                //
                // `NonZeroU32::MIN` (not `::new(1).unwrap()`): this runs in
                // ISR context, so the bit constant must not risk pulling in
                // any panic-formatting machinery even though `unwrap` here
                // could never actually panic — `MIN` sidesteps the question
                // entirely.
                let _ = notifier.notify_and_yield(core::num::NonZeroU32::MIN);
            })
        }
        .map_err(|_| RadioError::Spi)?;

        // Deliberately NOT armed here — see "When the one arm happens" above.
        // `Radio::init` runs before the GNSS UART1 driver is installed, and the
        // GPIO ISR service install this would perform is a non-shared
        // `LOWMED` line that core 0 does not have spare at that point.
        Ok(Self {
            dio1,
            notification,
            fired,
            arm: ArmOnceState::unarmed(),
        })
    }

    /// THE one arm: install the GPIO ISR service (first call only, inside
    /// ESP-IDF), set DIO1's interrupt type to level-triggered, and enable it.
    ///
    /// Called from [`Self::prepare_to_block`] on the first blocking wait —
    /// never from `new`, and never again. See this type's "When the one arm
    /// happens" doc for why the deferral is load-bearing (it is what keeps
    /// UART1's interrupt allocatable) and `firmware_core::interrupt_budget`
    /// for the ledger.
    fn arm(&mut self) -> bool {
        let armed = self
            .dio1
            .set_interrupt_type(InterruptType::HighLevel)
            .and_then(|()| self.dio1.enable_interrupt())
            .is_ok();
        self.arm.note_armed(armed);
        if !armed {
            // One line, once — NOT per wait. This is the observability the old
            // per-wait fallback log provided, without putting a stdio lock on
            // the RX poll path. A failed arm is not an init error: the wait
            // degrades to the bounded spin-poll for the rest of the run, and
            // the state machine makes that permanent so this fires once.
            log::warn!(
                "radio: DIO1 interrupt arm failed on the first blocking wait — \
                 every wait will use the bounded spin-poll"
            );
        }
        armed
    }

    /// The exact spin-poll this driver used before the interrupt work — the
    /// fallback whenever the interrupt path is unusable (see "Fallback"
    /// doc). Bounded by an ABSOLUTE deadline so a mid-wait degradation never
    /// restarts the caller's budget.
    fn spin_poll_until(dio1: &mut PinDriver<'_, Input>, deadline: u64) -> Dio1WaitOutcome {
        loop {
            if dio1.is_high() {
                return Dio1WaitOutcome::Asserted;
            }
            if uptime_ms() >= deadline {
                return Dio1WaitOutcome::TimedOut;
            }
            FreeRtos::delay_ms(1);
        }
    }

    /// Prepare to block. Performs the one-time arm if it has not happened yet
    /// (see [`Self::arm`]), consumes the ISR's `fired` latch, and — if a fire
    /// disabled the pin interrupt — flips the interrupt-enable bit back on with
    /// the register-level `gpio_intr_enable`, NOT `PinDriver::enable_interrupt`,
    /// which would re-enter the GPIO ISR service/registration path this type
    /// exists to keep off the wait path.
    ///
    /// Returns `false` when the wait must use the bounded spin-poll instead
    /// (the one arm failed, or a re-enable did). Each failure transition is
    /// logged exactly once: `ArmOnceState` then keeps returning `SpinPoll`, so
    /// neither warn is reachable again.
    fn prepare_to_block(&mut self) -> bool {
        if self.fired.swap(false, Ordering::AcqRel) {
            self.arm.note_fired();
        }
        match self.arm.next_action() {
            InterruptAction::Arm => self.arm(),
            InterruptAction::SpinPoll => false,
            InterruptAction::Block => true,
            InterruptAction::ReEnable => {
                // SAFETY: plain IDF driver call on this driver's own pin.
                // The GPIO ISR service and this pin's handler were installed
                // exactly once by `arm()`; this only sets the pin's
                // interrupt-enable bit back on, exactly reversing the
                // `gpio_intr_disable` that `esp-idf-hal`'s ISR entry point
                // performs before invoking our callback. The pin is valid
                // (constructed from a `PinDriver`), the service is installed
                // (the one arm succeeded, otherwise `ArmOnceState` would
                // answer `SpinPoll`), and this runs in non-ISR context (the
                // dispatcher task), matching `PinDriver::enable_interrupt`'s
                // documented requirement.
                let reenabled = unsafe {
                    EspError::convert(esp_idf_hal::sys::gpio_intr_enable(self.dio1.pin() as _))
                }
                .is_ok();
                self.arm.note_reenable(reenabled);
                if !reenabled {
                    log::warn!(
                        "radio: DIO1 interrupt re-enable failed — every subsequent wait will use the bounded spin-poll"
                    );
                }
                reenabled
            }
        }
    }
}

impl Dio1Wait for GpioDio1Wait<'_> {
    fn kind(&self) -> Dio1WaitKind {
        Dio1WaitKind::Notify
    }

    fn wait_high(&mut self, timeout_ms: u32) -> Dio1WaitOutcome {
        // Fast path only — see this type's doc for why this check is not
        // load-bearing for correctness. Deliberately BEFORE any driver call:
        // a latched line needs neither an arm nor a re-enable.
        if self.dio1.is_high() {
            return Dio1WaitOutcome::Asserted;
        }
        if self.arm.is_fallback() {
            return Self::spin_poll_until(&mut self.dio1, uptime_ms() + timeout_ms as u64);
        }
        if !self.prepare_to_block() {
            return Self::spin_poll_until(&mut self.dio1, uptime_ms() + timeout_ms as u64);
        }
        // Track an absolute deadline (not a per-wait timeout) so a spurious
        // or stale wake does not restart the budget — see this type's
        // "Postcondition" doc: a wake is a hint, the line is the truth, and
        // re-waiting after a stale one must still honour the caller's
        // original `timeout_ms`.
        let deadline = uptime_ms() + timeout_ms as u64;
        loop {
            let now = uptime_ms();
            if now >= deadline {
                // Timed out — leave the interrupt armed (see "Timeout path"
                // doc above); we never disable/re-arm per wait.
                return Dio1WaitOutcome::TimedOut;
            }
            let ticks = TickType::new_millis(deadline - now).ticks();
            if self.notification.wait(ticks).is_some() {
                // A notification is a hint, not a snapshot of the line (see
                // "Postcondition" doc above) — re-check before trusting it.
                if self.dio1.is_high() {
                    // The ISR already disabled the pin interrupt; leave the
                    // `fired` latch set so the next blocking wait re-enables
                    // it once. A fast-path Asserted here (or next call, if
                    // the latch is still high) needs no interrupt at all.
                    return Dio1WaitOutcome::Asserted;
                }
                // Stale/spurious: the notification is already consumed, so
                // looping back genuinely re-blocks for the remaining
                // deadline rather than spinning. The `fired` latch was set by
                // the ISR that produced this notification; the prepare below
                // flips the interrupt back on before that block (a no-op if
                // a fresh fire already did so).
                //
                // Observability: this is the exact condition the checkpoint
                // gate found undetectable in the field (a silently dropped
                // TX with no signal it ever happened) — one `debug!` per
                // occurrence turns "how often does this race actually fire
                // on real hardware" from an open question into something a
                // log capture answers directly. It is bounded by fires, not
                // by polls: each stale wake consumes one notification, and
                // the only producer is an actual DIO1 assertion.
                log::debug!(
                    "radio: stale DIO1 notification observed with the line low — waiting for a genuine edge"
                );
                if !self.prepare_to_block() {
                    // Degraded mid-wait (a failed re-enable): finish THIS
                    // wait with the bounded spin-poll, still honouring the
                    // caller's original absolute deadline.
                    return Self::spin_poll_until(&mut self.dio1, deadline);
                }
            } else {
                // Timed out — leave the interrupt armed, exactly as above.
                return Dio1WaitOutcome::TimedOut;
            }
        }
    }
}

/// Finite hardware TX timeout to program into `SetTx`, in the command's
/// 15.625 µs steps (`timeout_steps = ms × 64`, DS_SX1261-2 V2.1 §13.1.4).
///
/// # Why a hardware timeout at all
///
/// `SetTx` with timeout `0x000000` means *no timeout*: the SX1262 stays in TX
/// with its PA energised until a `SetStandby`/`SetRx`/`SetCad` command arrives.
/// If the host-side TxDone wait misses its IRQ — a DIO1 glitch, an SPI hiccup,
/// a task stall, a watchdog hiccup — nothing ever issues that command, and the
/// PA transmits indefinitely. The datasheet singles out this exact use: the TX
/// timeout "can be used as a security to ensure that if for any reason the Tx
/// is aborted or does not succeed (i.e. the TxDone IRQ is never triggered), the
/// TxTimeout prevents the system from waiting for an undefined amount of time"
/// (§13.1.4). It is the last-resort backstop *under* the active abort in
/// [`Radio::transmit`], which is the primary recovery.
///
/// # Derivation and margin
///
/// `airtime_ms` is the same analytic airtime `transmit` returns and the caller
/// budgets for, computed from the packet parameters in use (SF7 / 62.5 kHz /
/// CR4/5 / 8-symbol preamble / explicit header / CRC on) by
/// `crate::dispatcher::lora_airtime_ms`. The budget is `2 × airtime + 500 ms`:
///
/// - `1 × airtime` covers the frame itself and `+ TX_SLACK_MS` is the same
///   fixed slack the host-side wait already allows, so a healthy frame can
///   never be cut short even if the analytic airtime runs slightly under the
///   real one (it is `ceil`-ed, so normally it does not);
/// - the second `airtime` makes the hardware timeout strictly *longer* than the
///   host-side deadline (`airtime + TX_SLACK_MS`, unchanged), so the host's own
///   abort is always the first thing to run and the radio-level timer fires
///   only in the case this fix exists for — software never got to run the abort
///   at all. That is why the margin is 2× and not 1×: a 1× budget would race
///   the host deadline and could truncate a legitimate frame.
///
/// At the locked preset a 255-byte frame is ≈800 ms of airtime, so the largest
/// value this can yield is ≈2100 ms ≈ 134 400 steps — far below
/// [`SET_TX_TIMEOUT_MAX_STEPS`], which is unreachable here and present only as
/// an overflow guard.
fn tx_timeout_steps(airtime_ms: u32) -> u32 {
    let budget_ms = airtime_ms.saturating_mul(2).saturating_add(TX_SLACK_MS);
    budget_ms
        .saturating_mul(SET_TX_TIMEOUT_STEPS_PER_MS)
        .min(SET_TX_TIMEOUT_MAX_STEPS)
}

// ── Radio struct ──────────────────────────────────────────────────────────────

/// What the radio is allowed to do on TX for this build.
///
/// This is deliberately a two-variant permission, not a runtime board lookup:
/// the damaging decision (whether an external FEM PA path may be keyed) is a
/// compile-time board fact. The T-Deck has no FEM, so `Direct` preserves its
/// existing behaviour byte-for-byte. The Heltec build carries the FEM kind and
/// mode into [`checked_radio_dbm`], which refuses TX entirely while the mode is
/// [`FemMode::Disabled`] or [`FemMode::RxOnly`] and accepts `Pa22` only at the
/// PA-safe drive — see `Radio::transmit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxPath {
    /// No external FEM: the SX1262's own PA is the whole TX path.
    Direct,
    /// External FEM fitted; every TX must pass the board model's clamp.
    /// Heltec builds only — the T-Deck has no FEM, so the default build does
    /// not even carry the variant.
    #[cfg(feature = "board-heltec-v4")]
    Fem { kind: FemKind, mode: FemMode },
}

/// SX1262 radio driver.
pub struct Radio<'d> {
    spi: SpiDeviceDriver<'d, &'d SpiDriver<'d>>,
    rst: PinDriver<'d, Output>,
    busy: PinDriver<'d, Input>,
    dio1: GpioDio1Wait<'d>,
    /// SPI2 bus-hold probe (D9/D11) — see [`crate::board_pins::spi_probe`]'s
    /// doc for the pin choice and rationale. `--features diagnostics` only;
    /// every read site is `#[cfg]`-gated the same way, so this field does not
    /// exist at all in a non-diagnostics build (no idle GPIO claimed in
    /// production).
    #[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
    probe: PinDriver<'d, Output>,
    /// TX permission for this board build — checked before any TX SPI
    /// transaction. See [`TxPath`].
    tx_path: TxPath,
    /// KCT8103L TX-path control (CTX, GPIO5). Raised only for the keyed
    /// interval of one `transmit` and lowered on every exit path; see
    /// [`crate::board_pins::FemTxGate`] and [`Radio::end_fem_tx`]. The
    /// Heltec build only — the T-Deck has no FEM control line.
    #[cfg(feature = "board-heltec-v4")]
    fem_tx: FemTxGate,
    /// SX1262 reference-oscillator supply from the board profile.
    tcxo_voltage: TcxoVoltage,
    /// `true` while the radio is armed in continuous RX (SetRx 0xFFFFFF).
    /// `transmit` and `channel_activity_detection` clear it because they take
    /// the radio out of RX; `ensure_continuous_rx` re-arms only when it is clear,
    /// so the steady state issues SetRx exactly once and never re-arms per loop.
    in_continuous_rx: bool,
    /// `ESP_PM_APB_FREQ_MAX` lock (meshcadet-power-optimization Phase 7) —
    /// see `crate::pm`'s module doc. Acquired/released around every SPI2
    /// transaction (`write_cmd`/`spi_transfer`, the two funnel points every
    /// command on this driver goes through) so an APB frequency change can
    /// never land mid-transaction.
    apb_lock: crate::pm::ApbFreqMaxLock,
}

impl<'d> Radio<'d> {
    /// Initialise the SX1262 at the locked MeshCadet preset.
    ///
    /// Performs a hardware reset, waits for BUSY to deassert, then programs
    /// all modulation/packet/PA/sync-word registers.  Leaves the radio in
    /// Standby-XOSC mode, ready for `transmit()` or `start_receive()`.
    pub fn init(
        spi: SpiDeviceDriver<'d, &'d SpiDriver<'d>>,
        rst: PinDriver<'d, Output>,
        busy: PinDriver<'d, Input>,
        dio1: PinDriver<'d, Input>,
        tx_path: TxPath,
        tcxo_voltage: TcxoVoltage,
        #[cfg(feature = "board-heltec-v4")] fem_tx: FemTxGate,
        #[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))] probe: PinDriver<'d, Output>,
        apb_lock: crate::pm::ApbFreqMaxLock,
    ) -> Result<Self, RadioError> {
        let dio1 = GpioDio1Wait::new(dio1)?;
        let mut radio = Self {
            spi,
            rst,
            busy,
            dio1,
            tx_path,
            tcxo_voltage,
            #[cfg(feature = "board-heltec-v4")]
            fem_tx,
            #[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
            probe,
            in_continuous_rx: false,
            apb_lock,
        };
        radio.hardware_reset()?;
        radio.configure_tcxo()?;
        radio.configure_preset()?;
        Ok(radio)
    }

    // ── Transmit ─────────────────────────────────────────────────────────────

    /// Transmit `frame` (already fully encoded wire bytes).
    ///
    /// Blocks until the TxDone IRQ fires, with a host-side deadline of the
    /// analytic airtime + `TX_SLACK_MS`. Returns the actual airtime in
    /// milliseconds.
    ///
    /// `SetTx` is issued with a finite hardware timeout derived from that same
    /// airtime (see `tx_timeout_steps`), long enough never to truncate a
    /// healthy frame and short enough that a missed TxDone IRQ cannot leave the
    /// PA transmitting indefinitely. If the host-side wait still times out, the
    /// radio is actively returned to standby before [`RadioError::TxTimeout`]
    /// is returned — see `abort_tx`.
    ///
    /// # Antenna safety — read before enabling TX on a board
    ///
    /// **Firmware cannot detect whether an antenna is attached.** Do not enable
    /// TX by default on a board whose antenna has not been verified: the
    /// SX1262 still reports TxDone, and the PA dissipates the reflected power
    /// instead of radiating it. On the Heltec V4.3 the KCT8103L PA path has no
    /// TX bypass, so every TX is a PA-path TX. The 9 dBm radio drive derived by
    /// `radio_dbm_for_antenna(22, Kct8103L, Pa22)` and validated against
    /// `checked_radio_dbm` is what keeps the PA's input inside its rating;
    /// requesting 22 dBm directly at the radio on this path is refused because
    /// it is the documented way to destroy the front end.
    ///
    /// # Brownout caveat
    ///
    /// High-power TX can brown out on a weak cell — the hardware review
    /// measured ~750 mA peaks on the 28 dBm boost path and ~400 mA at 22 dBm —
    /// and a brownout resets the SoC mid-frame, which is also a flash write
    /// hazard. The Heltec battery path is now real (schematic 390k/100k
    /// divider, ADC1_CH0/GPIO1, enable GPIO37), and the dispatcher loop blocks
    /// TX below `firmware_core::battery_heltec::TX_LOW_VOLTAGE_BLOCK_MV`
    /// (3.3 V, below the cell's knee) once the meter has boot-settled and is
    /// not reporting external power. This is a voltage guard, not an
    /// impedance/health measurement: a cell that is above 3.3 V but has very
    /// high internal resistance can still sag under a PA pulse, so an antenna
    /// and a supply that can carry the PA remain mandatory.
    pub fn transmit(&mut self, frame: &[u8]) -> Result<u32, RadioError> {
        // 1. TX permission is checked BEFORE any SPI transaction and before
        //    CTX is raised, so a refusal never keys the PA. `FemMode::Disabled`
        //    and `FemMode::RxOnly` refuse even 0 dBm; an unknown FEM resolves
        //    to Disabled inside `checked_radio_dbm`. The T-Deck's `Direct` path
        //    is unchanged.
        match self.tx_path {
            TxPath::Direct => {}
            #[cfg(feature = "board-heltec-v4")]
            TxPath::Fem { kind, mode } => {
                if let Err(error) = checked_radio_dbm(TX_POWER_DBM, kind, mode) {
                    // Refused: no SPI has run and CTX was never raised. Drive
                    // the safe level anyway so "refused" has the same FEM
                    // postcondition as every other outcome, even if an earlier
                    // attempt's cleanup did not complete.
                    self.fem_tx.lower();
                    return Err(RadioError::TxRefused(error));
                }
            }
        }
        let n = frame.len().min(255) as u8;
        let airtime = crate::dispatcher::lora_airtime_ms(n as usize);

        // 2. Prepare the whole TX with the PA path still deselected. Every `?`
        //    in `prepare_tx` exits with CTX low, so there is nothing to unwind.
        self.prepare_tx(n, frame)?;

        // 3. Select the FEM PA path for the keyed interval only. VFEM and CSD
        //    have been up since `board_pins::heltec_early_init`; `FemTxGate`
        //    cannot exist before that sequence completes, so CTX cannot be
        //    raised into an unpowered FEM.
        #[cfg(feature = "board-heltec-v4")]
        if let Err(e) = self.fem_tx.raise() {
            self.fem_tx.lower();
            log::error!(
                "radio: FEM CTX could not be raised ({e:?}) — TX abandoned before SetTx with the PA path deselected"
            );
            return Err(RadioError::FemControl);
        }

        // 4. Key the radio and wait for TxDone. Every `?`/early return inside
        //    `key_and_wait` returns here, to step 5 — no path from CTX-high
        //    back to the caller bypasses the single cleanup call below.
        let result = self.key_and_wait(airtime);

        // 5. SINGLE exit funnel for the CTX-high interval: success, timeout,
        //    SPI error and every other `?` all leave through here, which stops
        //    the radio, drives CTX low (ADR-0017 D3 steps 4→5) and re-arms RX.
        #[cfg(feature = "board-heltec-v4")]
        self.end_fem_tx();

        result
    }

    /// Program the payload, packet parameters and TX IRQ mask, with the PA path
    /// still deselected.
    ///
    /// Split out of [`Self::transmit`] so the whole CTX-high interval is the
    /// single `key_and_wait` call between [`crate::board_pins::FemTxGate::raise`]
    /// and [`Self::end_fem_tx`]: a `?` here cannot strand CTX high because CTX
    /// has not been raised yet.
    fn prepare_tx(&mut self, n: u8, frame: &[u8]) -> Result<(), RadioError> {
        self.wait_not_busy()?;
        // Set payload length in packet params (field index 2 = PayloadLength)
        self.set_packet_params(n)?;

        self.wait_not_busy()?;
        // Write payload into TX buffer at offset 0
        let mut cmd = [0u8; 2 + 255];
        cmd[0] = CMD_WRITE_BUFFER;
        cmd[1] = 0x00; // buffer offset
        cmd[2..2 + frame.len()].copy_from_slice(frame);
        self.spi_transfer(&mut cmd[..2 + frame.len()])?;

        self.wait_not_busy()?;
        // Enable TxDone + Timeout IRQs on DIO1
        self.write_cmd(&[
            CMD_SET_DIO_IRQ_PARAMS,
            0x00, (IRQ_TX_DONE as u8),   // IRQ mask hi/lo
            0x00, (IRQ_TX_DONE as u8),   // DIO1 mask hi/lo
            0x00, 0x00,                  // DIO2
            0x00, 0x00,                  // DIO3
        ])?;
        self.clear_irq(0xFFFF)?;

        // SetTx takes the radio out of continuous RX, so clear the armed flag —
        // `ensure_continuous_rx` re-arms it after this TX (on the Heltec build
        // `end_fem_tx` re-arms it immediately; the T-Deck's next `try_receive`
        // does so exactly as before).
        self.in_continuous_rx = false;
        Ok(())
    }

    /// Issue `SetTx` with the finite hardware timeout and wait for TxDone.
    ///
    /// On the Heltec build this is the entire interval in which CTX (and, via
    /// DIO2/CPS, the FEM's PA path) is selected. Its caller is the single
    /// cleanup funnel in [`Self::transmit`]; this function deliberately returns
    /// every outcome through that caller rather than lowering CTX itself.
    fn key_and_wait(&mut self, airtime: u32) -> Result<u32, RadioError> {
        // SetTx with a FINITE hardware timeout — never 0 ("no timeout"): see
        // `tx_timeout_steps` for the derivation and for why a missed TxDone IRQ
        // must not be able to leave the PA on.
        let hw_timeout_steps = tx_timeout_steps(airtime);
        self.wait_not_busy()?;
        self.write_cmd(&[
            CMD_SET_TX,
            ((hw_timeout_steps >> 16) & 0xFF) as u8,
            ((hw_timeout_steps >> 8) & 0xFF) as u8,
            (hw_timeout_steps & 0xFF) as u8,
        ])?;

        // Wait for TxDone on DIO1 (interrupt/notification-driven — see
        // `GpioDio1Wait`'s doc for the re-arm-race and lost-wakeup argument).
        // Generous timeout above the analytically computed airtime; unchanged,
        // and deliberately shorter than the hardware timeout above so this
        // recovery wins the race and the radio timer is only the backstop for
        // "this task never ran again". `Dio1Wait::wait_high` is infallible by
        // signature (an ISR-arm failure degrades to the bounded spin-poll
        // inside `GpioDio1Wait`), so `TimedOut` is the only failure it can
        // report.
        let tx_start_ms = uptime_ms();
        let deadline_ms = (airtime as u64 + TX_SLACK_MS as u64).min(u32::MAX as u64) as u32;
        if self.dio1.wait_high(deadline_ms) == Dio1WaitOutcome::TimedOut {
            log::warn!(
                "radio: TX timed out — no TxDone after {}ms (airtime {}ms, radio TxTimeout {} steps = {}ms); aborting TX to standby",
                uptime_ms().saturating_sub(tx_start_ms),
                airtime,
                hw_timeout_steps,
                hw_timeout_steps / SET_TX_TIMEOUT_STEPS_PER_MS,
            );
            self.abort_tx();
            return Err(RadioError::TxTimeout);
        }
        self.clear_irq(IRQ_TX_DONE)?;
        Ok(airtime)
    }

    /// Leave the Heltec FEM in its safe, RX-selected state after a TX attempt.
    ///
    /// The order is ADR-0017 D3's, applied to the TX error paths as well:
    /// 1. **stop the radio** (D3 step 4) — [`Self::abort_tx`] issues
    ///    `SetStandby(XOSC)`, which is the SX1262's only abort. On a successful
    ///    TX the radio has already returned to standby, so this is an
    ///    idempotent re-assert of a defined state, not a second abort.
    /// 2. **CTX low** (D3 step 5) — only now, with the radio in standby and
    ///    DIO2/CPS low, is the PA path deselected.
    /// 3. **return to RX** — re-arm continuous RX, best-effort. A failure here
    ///    is logged and retried by the next `try_receive`; it must not turn a
    ///    completed TX into an error.
    ///
    /// Called unconditionally for every `key_and_wait` outcome, including the
    /// finite-timeout abort and any SPI error after `SetTx` was issued.
    #[cfg(feature = "board-heltec-v4")]
    fn end_fem_tx(&mut self) {
        self.abort_tx();
        self.fem_tx.lower();
        if let Err(e) = self.ensure_continuous_rx() {
            log::warn!(
                "radio: TX cleanup — re-arming continuous RX failed ({e:?}); next poll retries"
            );
        }
    }

    // ── Receive ──────────────────────────────────────────────────────────────

    /// Arm the radio for TRUE continuous RX and enable RxDone + CrcErr on DIO1.
    ///
    /// Issues `SetRx` with the 24-bit timeout 0xFFFFFF (DS_SX1261-2 V2.1
    /// §13.1.5 = continuous RX): the radio never times out and stays in RX
    /// across packets. RxDone latches DIO1 high the instant a packet completes
    /// and holds it until cleared, so a packet whose preamble arrives *between*
    /// software polls is still demodulated and waiting at the next poll — the
    /// property the old windowed `SetRx`/standby-on-timeout path lacked.
    ///
    /// Always issues the SPI commands and sets `in_continuous_rx`. Prefer
    /// `ensure_continuous_rx` on the hot path so re-arming happens only after a
    /// TX or CAD pass actually took the radio out of RX.
    pub fn start_continuous_rx(&mut self) -> Result<(), RadioError> {
        self.wait_not_busy()?;
        // Enable RxDone + CrcErr IRQs on DIO1.
        self.write_cmd(&[
            CMD_SET_DIO_IRQ_PARAMS,
            (IRQ_RX_DONE >> 8) as u8, (IRQ_RX_DONE | IRQ_CRC_ERR) as u8,
            (IRQ_RX_DONE >> 8) as u8, (IRQ_RX_DONE | IRQ_CRC_ERR) as u8,
            0x00, 0x00,
            0x00, 0x00,
        ])?;
        self.clear_irq(0xFFFF)?;
        // SetRx 0xFFFFFF = continuous RX. Issued ONCE; not re-armed per loop.
        self.wait_not_busy()?;
        self.write_cmd(&[CMD_SET_RX, 0xFF, 0xFF, 0xFF])?;
        self.in_continuous_rx = true;
        Ok(())
    }

    /// Ensure the radio is listening in continuous RX, re-arming only if a TX or
    /// CAD pass cleared the armed flag. A genuine no-op (zero SPI traffic) when
    /// already in RX — this is what eliminates the per-loop re-arm and the
    /// standby gap that made the windowed path drop async inbound packets.
    pub fn ensure_continuous_rx(&mut self) -> Result<(), RadioError> {
        if !self.in_continuous_rx {
            self.start_continuous_rx()?;
        }
        Ok(())
    }

    /// Poll the continuously-listening radio for a completed packet.
    ///
    /// The radio is (and remains) in continuous RX for the entire call: this
    /// only watches DIO1 for up to `poll_ms` to give the dispatcher a yield
    /// cadence — it is NOT a listening window. It never re-arms `SetRx` and
    /// never drops to standby, so nothing is missed between calls.
    ///
    /// Returns `Ok(None)` if no packet has completed, `Ok(Some(len))` with `buf`
    /// filled on RxDone, or `Err(CrcError)` on a CRC failure (RSSI/SNR remain
    /// valid via `get_packet_status` until the next RX operation).
    pub fn try_receive(
        &mut self,
        buf: &mut [u8; 255],
        poll_ms: u32,
    ) -> Result<Option<usize>, RadioError> {
        // Arm continuous RX if a prior TX/CAD took us out of it; no-op otherwise.
        self.ensure_continuous_rx()?;

        // Watch DIO1 for up to `poll_ms` (interrupt/notification-driven — see
        // `GpioDio1Wait`'s doc). The radio stays in continuous RX throughout:
        // this is NOT a listening window, it does NOT re-arm RX and does NOT
        // drop to standby on expiry, so nothing is missed regardless of
        // `poll_ms`'s value — see this function's own doc above.
        if self.dio1.wait_high(poll_ms) == Dio1WaitOutcome::TimedOut {
            return Ok(None);
        }

        // A DIO1 edge fired — read and clear the IRQ. In continuous RX the radio
        // keeps listening after RxDone, so `in_continuous_rx` stays true.
        let irq = self.get_irq()?;
        self.clear_irq(0xFFFF)?;
        if irq & IRQ_CRC_ERR != 0 {
            return Err(RadioError::CrcError);
        }
        if irq & IRQ_RX_DONE == 0 {
            return Ok(None);
        }

        // GetRxBufferStatus → (payloadLength, rxBufferOffset)
        let status = self.get_rx_buffer_status()?;
        let payload_len = status.0 as usize;
        let offset = status.1;

        // ReadBuffer
        let mut read_cmd = [0u8; 3 + 255];
        read_cmd[0] = CMD_READ_BUFFER;
        read_cmd[1] = offset;
        read_cmd[2] = 0x00; // NOP status byte
        self.spi_transfer(&mut read_cmd[..3 + payload_len])?;
        buf[..payload_len].copy_from_slice(&read_cmd[3..3 + payload_len]);

        Ok(Some(payload_len))
    }

    // ── Channel Activity Detection ────────────────────────────────────────────

    /// Perform a single CAD pass.
    ///
    /// Returns `true` if channel activity was detected (back off before TX).
    pub fn channel_activity_detection(&mut self) -> Result<bool, RadioError> {
        self.wait_not_busy()?;
        // SetCad is only valid from STANDBY (DS §13.1.7 / Table 11-3). The
        // continuous-RX refactor holds SetRx 0xFFFFFF and never drops to
        // standby, so issuing SetCad while still in RX leaves CadDone unfired
        // and every poll times out (CadTimeout). Take the radio out of
        // continuous RX into STDBY_XOSC first; the next `try_receive` re-arms
        // continuous RX (in_continuous_rx is cleared below).
        self.write_cmd(&[CMD_SET_STANDBY, STDBY_XOSC])?;
        self.in_continuous_rx = false;
        self.wait_not_busy()?;
        // CAD params: 2 CAD symbols, peak threshold / min threshold per Semtech AN
        self.write_cmd(&[
            CMD_SET_CAD_PARAMS,
            0x02,  // cadSymbolNum = CAD_ON_4_SYMB (Table 13-58: 0x02 = 4 symbols)
            0x22,  // cadDetPeak (SF7 recommended value)
            0x0A,  // cadDetMin
            0x00,  // cadExitMode = 0 (return to STBY after CAD)
            0x00, 0x00, 0x00, // cadTimeout (unused for exit mode 0)
        ])?;
        self.clear_irq(0xFFFF)?;
        self.write_cmd(&[
            CMD_SET_DIO_IRQ_PARAMS,
            (IRQ_CAD_DONE >> 8) as u8, ((IRQ_CAD_DONE | IRQ_CAD_DETECTED) as u8),
            (IRQ_CAD_DONE >> 8) as u8, ((IRQ_CAD_DONE | IRQ_CAD_DETECTED) as u8),
            0x00, 0x00,
            0x00, 0x00,
        ])?;

        // The radio is already in STDBY_XOSC (set above) and the armed flag is
        // cleared, so SetCad runs from a CAD-valid state and CadDone will fire.
        self.wait_not_busy()?;
        self.write_cmd(&[CMD_SET_CAD])?;

        // Wait up to 20 ms for CAD completion (interrupt/notification-driven
        // — see `GpioDio1Wait`'s doc). 20 ms is unchanged from the spin-poll
        // this replaces: it is a margin above the real CAD_ON_4_SYMB
        // hardware time (~8.2 ms at this preset's SF7/62.5 kHz — 4 symbols ×
        // symbol time), not a scheduler-cadence knob, so removing the
        // spin-poll's 1 ms quantization does not change what deadline is
        // correct here.
        if self.dio1.wait_high(20) == Dio1WaitOutcome::TimedOut {
            return Err(RadioError::CadTimeout);
        }

        let irq = self.get_irq()?;
        self.clear_irq(0xFFFF)?;
        Ok(irq & IRQ_CAD_DETECTED != 0)
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    fn hardware_reset(&mut self) -> Result<(), RadioError> {
        self.rst.set_low().map_err(|_| RadioError::Spi)?;
        FreeRtos::delay_ms(1);
        self.rst.set_high().map_err(|_| RadioError::Spi)?;
        FreeRtos::delay_ms(10);
        self.wait_not_busy()
    }

    /// Power and start the DIO3-controlled TCXO, then recalibrate.
    ///
    /// The T-Deck Plus SX1262 derives its reference clock from a TCXO whose
    /// supply is gated by the chip's DIO3 pin. After reset the part runs on its
    /// internal RC oscillator (STDBY_RC); if we switch straight to XOSC the
    /// crystal/TCXO oscillator never receives power, never starts, and BUSY
    /// latches high forever (the BusyTimeout fault). This sequence — drawn from
    /// the SX1262 datasheet §9.2.2 / §13.3.6 and §13.1.12 — must run before any
    /// SetStandby(XOSC):
    ///   1. SetStandby(STDBY_RC)
    ///   2. SetDIO3AsTcxoCtrl(voltage, startup-timeout)
    ///   3. Calibrate(all blocks)  [reference clock changed → recalibrate]
    ///   4. SetRegulatorMode(DC-DC) — stock RadioLib issues this immediately
    ///      after the post-reset Calibrate(all), still in STDBY_RC, before any
    ///      packet/frequency configuration (`SX126x::modSetup()`).
    fn configure_tcxo(&mut self) -> Result<(), RadioError> {
        // 1. Ensure we are on the internal RC oscillator before touching DIO3.
        self.write_cmd(&[CMD_SET_STANDBY, STDBY_RC])?;
        self.wait_not_busy()?;

        // 2. SetDIO3AsTcxoCtrl: power the TCXO from DIO3 at the voltage the
        //    board profile declares (1.6 V T-Deck, 1.8 V Heltec V4); 24-bit
        //    startup timeout in 15.625 µs steps (DS Table 13-35).
        let tcxo_ctrl = tcxo_ctrl_byte(self.tcxo_voltage);
        self.write_cmd(&[
            CMD_SET_DIO3_AS_TCXO_CTRL,
            tcxo_ctrl,
            ((TCXO_TIMEOUT_STEPS >> 16) & 0xFF) as u8,
            ((TCXO_TIMEOUT_STEPS >> 8) & 0xFF) as u8,
            (TCXO_TIMEOUT_STEPS & 0xFF) as u8,
        ])?;
        self.wait_not_busy()?;
        log::info!(
            "radio: TCXO DIO3 = {:?} (ctrl byte 0x{:02X}), startup {} µs",
            self.tcxo_voltage,
            tcxo_ctrl,
            TCXO_TIMEOUT_STEPS * 15_625 / 1000,
        );

        // 3. Recalibrate all blocks now the reference clock has changed.
        self.write_cmd(&[CMD_CALIBRATE, CALIBRATE_ALL])?;
        // Full calibration takes up to ~3.5 ms; BUSY rises during it. Give margin
        // before polling so wait_not_busy observes a settled line.
        FreeRtos::delay_ms(5);
        self.wait_not_busy()?;

        // 4. SetRegulatorMode(DC-DC) — still in STDBY_RC. Reset default is
        //    LDO-only; stock nodes run DC-DC (RadioLib `useRegulatorLDO`
        //    defaults false), matching the T-Deck Plus's DC-DC-capable supply.
        self.write_cmd(&[CMD_SET_REGULATOR_MODE, REGULATOR_DCDC])?;
        self.wait_not_busy()?;
        Ok(())
    }

    fn configure_preset(&mut self) -> Result<(), RadioError> {
        // 1. Standby (XOSC) — safe now that the TCXO is powered and started.
        self.write_cmd(&[CMD_SET_STANDBY, STDBY_XOSC])?;
        self.wait_not_busy()?;

        // 2. Packet type = LoRa (0x01)
        self.write_cmd(&[CMD_SET_PACKET_TYPE, 0x01])?;
        self.wait_not_busy()?;

        // 3. RF frequency
        let fw = FREQ_WORD;
        self.write_cmd(&[
            CMD_SET_RF_FREQUENCY,
            ((fw >> 24) & 0xFF) as u8,
            ((fw >> 16) & 0xFF) as u8,
            ((fw >> 8) & 0xFF) as u8,
            (fw & 0xFF) as u8,
        ])?;
        self.wait_not_busy()?;

        // 4. CalibrateImage for the 902–928 MHz band (covers 910.525 MHz), issued
        //    after SetRfFrequency per DS §13.4.11. Distinct from the wideband
        //    Calibrate(0x7F) in configure_tcxo: this tunes image rejection for the
        //    specific RF band in use. Mirrors RadioLib SX1262::setFrequency() →
        //    calibrateImage(freq) around the SetRfFrequency call.
        //
        //    Same BUSY-rise race as the wideband Calibrate(0x7F) above: BUSY
        //    takes a moment to assert after the SPI transaction completes, so
        //    wait_not_busy()'s first check can read a not-yet-risen line and
        //    return immediately, treating a still-running calibration as done.
        //    Give it the same settling margin before polling.
        self.write_cmd(&[CMD_CALIBRATE_IMAGE, CAL_IMAGE_902MHZ_1, CAL_IMAGE_902MHZ_2])?;
        FreeRtos::delay_ms(2);
        self.wait_not_busy()?;

        // 5. TX-clamp antenna-mismatch erratum (DS_SX1261-2 V2.1 Chapter 15 §15.2):
        //    read-modify-write register 0x08D8, forcing bits [4:1] high to raise
        //    the PA clamping threshold. Preserves the other register bits — a
        //    blind overwrite would corrupt reset-default bits this register also
        //    carries. Mirrors RadioLib SX126x::fixPaClamping()'s
        //    `clampConfig |= 0x1E` read-modify-write, called after SetRfFrequency
        //    and before SetPaConfig/SetTxParams.
        let clamp_config = self.read_register(REG_TX_CLAMP_CONFIG)? | TX_CLAMP_CONFIG_MASK;
        self.write_cmd(&[
            CMD_WRITE_REGISTER,
            ((REG_TX_CLAMP_CONFIG >> 8) & 0xFF) as u8,
            (REG_TX_CLAMP_CONFIG & 0xFF) as u8,
            clamp_config,
        ])?;
        self.wait_not_busy()?;

        // 6. PA config (+22 dBm HP PA)
        self.write_cmd(&[CMD_SET_PA_CONFIG, PA_DUTY_CYCLE, PA_HP_MAX, 0x00, 0x01])?;
        self.wait_not_busy()?;

        // 7. TX params
        self.write_cmd(&[CMD_SET_TX_PARAMS, TX_POWER, RAMP_TIME])?;
        self.wait_not_busy()?;

        // 8. Modulation params: SF7, BW 62.5 kHz, CR 4/5, LDRO off
        self.write_cmd(&[CMD_SET_MODULATION_PARAMS, SF_CODE, BW_CODE, CR_CODE, LDRO_CODE])?;
        self.wait_not_busy()?;

        // 9. Packet params (initial payload length = 0; updated per-TX)
        self.set_packet_params(0)?;
        self.wait_not_busy()?;

        // 10. LoRa sync word: write 0x1424 (RadioLib PRIVATE) to regs 0x0740–0x0741
        //    WriteRegister opcode: 0x0D addr_hi addr_lo data...
        self.write_cmd(&[
            CMD_WRITE_REGISTER,
            ((REG_LORA_SYNC_WORD >> 8) & 0xFF) as u8,
            (REG_LORA_SYNC_WORD & 0xFF) as u8,
            SYNC_WORD_HI,
            SYNC_WORD_LO,
        ])?;
        self.wait_not_busy()?;

        // 11. Route DIO2 to the external RF switch (SetDIO2AsRfSwitchCtrl,
        //    opcode 0x9D, data 0x01). Two boards, one command, two meanings:
        //    the T-Deck Plus has no discrete RXEN/TXEN/LNA GPIO (see utilities.h)
        //    and its antenna SPDT needs DIO2 under radio control; the Heltec
        //    V4.3 KCT8103L has CTX on GPIO5 and takes **CPS from DIO2**, so this
        //    is what makes CPS follow TX/RX (`HIGH` in TX → PA path, `LOW` in
        //    RX → LNA path). Nothing else claims DIO2 — it is a radio pad, not
        //    a GPIO, and this is the only writer. The command is issued in
        //    STDBY while CTX is still low; CTX is only raised later by
        //    `transmit`, after this configuration. Mirrors stock RadioLib
        //    SX126x::begin() → setDio2AsRfSwitch(true).
        self.write_cmd(&[CMD_SET_DIO2_AS_RF_SWITCH_CTRL, DIO2_AS_RF_SWITCH])?;
        self.wait_not_busy()?;

        log::info!(
            "radio: SX1262 configured — 910.525 MHz / 62.5 kHz / SF7 / CR4/5 / \
             SetTxParams=+{} dBm / DIO2 RF-switch on (CPS on KCT8103L)",
            TX_POWER_DBM,
        );
        Ok(())
    }

    /// SetPacketParams for LoRa explicit-header, CRC-on, no IQ inversion.
    fn set_packet_params(&mut self, payload_len: u8) -> Result<(), RadioError> {
        let pre_hi = ((PREAMBLE_LEN >> 8) & 0xFF) as u8;
        let pre_lo = (PREAMBLE_LEN & 0xFF) as u8;
        self.write_cmd(&[
            CMD_SET_PACKET_PARAMS,
            pre_hi,      // preamble hi
            pre_lo,      // preamble lo
            0x00,        // header type: explicit (0x00)
            payload_len, // payload length
            0x01,        // CRC on
            0x00,        // IQ not inverted
        ])
    }

    /// Take the radio out of TX after a missed/failed TxDone.
    ///
    /// The SX1262 exposes no TX-abort opcode: any mode command terminates an
    /// in-progress `SetTx` (DS_SX1261-2 V2.1 §13.1.4), so `SetStandby` *is* the
    /// abort. This leaves the radio in the same state the successful path
    /// leaves it in — `STDBY_XOSC`, `in_continuous_rx == false` — which is the
    /// driver's existing convention for "next operation re-arms what it needs":
    /// every operation that waits on DIO1 programs its own IRQ mask, the payload
    /// length is rewritten per TX, and the next `try_receive` re-arms continuous
    /// RX through `ensure_continuous_rx`. A failed TX therefore wedges neither a
    /// following RX nor a following TX.
    ///
    /// Both commands are best-effort: this runs on the error path and must return
    /// the caller's typed `TxTimeout` rather than substitute a secondary SPI
    /// error. A failure is logged; the finite hardware timeout `transmit`
    /// programmed into `SetTx` (see [`tx_timeout_steps`]) still bounds the PA.
    fn abort_tx(&mut self) {
        let standby = self
            .wait_not_busy()
            .and_then(|()| self.write_cmd(&[CMD_SET_STANDBY, STDBY_XOSC]));
        if let Err(e) = standby {
            log::error!(
                "radio: TX abort — SetStandby failed ({:?}); the hardware TxTimeout is the remaining backstop",
                e,
            );
        }
        // Drop any IRQ that latched after the host-side wait gave up (a late
        // TxDone, or the radio's own TxTimeout), so the next operation starts
        // from a clean IRQ status instead of inheriting a stale latch.
        if let Err(e) = self.clear_irq(0xFFFF) {
            log::warn!("radio: TX abort — ClearIrqStatus failed ({:?})", e);
        }
        self.in_continuous_rx = false;
    }

    fn wait_not_busy(&mut self) -> Result<(), RadioError> {
        let deadline = uptime_ms() + 100; // 100 ms max
        while self.busy.is_high() {
            if uptime_ms() > deadline {
                return Err(RadioError::BusyTimeout);
            }
            FreeRtos::delay_ms(1);
        }
        Ok(())
    }

    fn write_cmd(&mut self, data: &[u8]) -> Result<(), RadioError> {
        let mut buf = [0u8; 16];
        let n = data.len().min(16);
        buf[..n].copy_from_slice(&data[..n]);
        // D9/D11 probe bracket — see `crate::board_pins::spi_probe`'s doc. High
        // immediately before the SPI acquire/wait point, low immediately after
        // the transaction returns; a probe-pin error is swallowed (`let _ =`)
        // so a diagnostics-only instrumentation fault can never fail a real SPI
        // transfer. Cost argued in `docs/perf/ui-perf-baseline.md` §9.1 (D9).
        #[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
        let _ = self.probe.set_high();
        // `ESP_PM_APB_FREQ_MAX` bracket (meshcadet-power-optimization
        // Phase 7, `crate::pm`) — SPI2's clock is APB-derived (constraint
        // P4); this must hold across the whole transaction, same span as
        // the diagnostics probe above.
        self.apb_lock.acquire();
        let result = self.spi.write(&buf[..n]).map_err(|_| RadioError::Spi);
        self.apb_lock.release();
        #[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
        let _ = self.probe.set_low();
        result
    }

    fn spi_transfer(&mut self, buf: &mut [u8]) -> Result<(), RadioError> {
        // Same D9/D11 probe bracket as `write_cmd` — see that fn's comment.
        #[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
        let _ = self.probe.set_high();
        // Same `ESP_PM_APB_FREQ_MAX` bracket as `write_cmd` — see that fn's
        // comment.
        self.apb_lock.acquire();
        let result = self.spi.transfer_in_place(buf).map_err(|_| RadioError::Spi);
        self.apb_lock.release();
        #[cfg(all(feature = "diagnostics", not(feature = "board-heltec-v4")))]
        let _ = self.probe.set_low();
        result
    }

    fn clear_irq(&mut self, mask: u16) -> Result<(), RadioError> {
        self.write_cmd(&[CMD_CLEAR_IRQ_STATUS, ((mask >> 8) & 0xFF) as u8, (mask & 0xFF) as u8])
    }

    fn get_irq(&mut self) -> Result<u16, RadioError> {
        let mut buf = [CMD_GET_IRQ_STATUS, 0x00, 0x00, 0x00];
        self.spi_transfer(&mut buf)?;
        Ok(((buf[2] as u16) << 8) | buf[3] as u16)
    }

    fn get_rx_buffer_status(&mut self) -> Result<(u8, u8), RadioError> {
        let mut buf = [CMD_GET_RX_BUFFER_STATUS, 0x00, 0x00, 0x00];
        self.spi_transfer(&mut buf)?;
        Ok((buf[2], buf[3])) // (payloadLength, rxBufferOffset)
    }

    /// ReadRegister: opcode(1) + addr_hi(1) + addr_lo(1) + status NOP(1) + data(1).
    /// The register value is clocked back during the final NOP byte (buf[4]).
    fn read_register(&mut self, addr: u16) -> Result<u8, RadioError> {
        let mut buf = [CMD_READ_REGISTER, ((addr >> 8) & 0xFF) as u8, (addr & 0xFF) as u8, 0x00, 0x00];
        self.spi_transfer(&mut buf)?;
        Ok(buf[4])
    }

    /// Read the last-received packet RSSI and SNR (SX1262 LoRa mode, DS §13.5.3).
    ///
    /// Call immediately after `try_receive` returns `Ok(Some(_))` or
    /// `Err(CrcError)` — the registers remain valid until the next RX operation.
    ///
    /// Returns `(rssi_raw, snr_raw)`:
    ///   - RSSI dBm  = -(rssi_raw as i32) / 2   (e.g. 140 → −70 dBm)
    ///   - SNR  dB   = (snr_raw  as i32) / 4    (signed; e.g. 28 → 7 dB)
    pub fn get_packet_status(&mut self) -> Result<(u8, i8), RadioError> {
        // GetPacketStatus: opcode(1) + status NOP(1) + rssiPkt(1) + snrPkt(1) + signalRssiPkt(1)
        // DS_SX1261-2 V2.1 §13.5.3, LoRa mode response layout.
        let mut buf = [CMD_GET_PACKET_STATUS, 0x00, 0x00, 0x00, 0x00];
        self.spi_transfer(&mut buf)?;
        // buf[1] = device status (ignored), buf[2] = rssiPkt, buf[3] = snrPkt (signed)
        Ok((buf[2], buf[3] as i8))
    }
}

// ── Radio error type ──────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioError {
    Spi,
    BusyTimeout,
    TxTimeout,
    CadTimeout,
    CrcError,
    /// TX refused by the board model before any SPI transaction — the FEM is
    /// disabled, unknown, or the requested power exceeds its clamp.
    #[cfg(feature = "board-heltec-v4")]
    TxRefused(RadioClampError),
    /// The Heltec FEM TX-path gate (CTX) could not be driven, so the TX was
    /// abandoned before `SetTx` with the PA path deselected. A GPIO fault, not
    /// an SPI one — kept distinct so the log names the failing side.
    #[cfg(feature = "board-heltec-v4")]
    FemControl,
}

impl core::fmt::Display for RadioError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            #[cfg(feature = "board-heltec-v4")]
            Self::TxRefused(error) => write!(f, "TX refused: {error}"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for RadioError {}

// ── Uptime helper ─────────────────────────────────────────────────────────────

/// Return FreeRTOS tick uptime in milliseconds.
#[inline]
fn uptime_ms() -> u64 {
    // esp_idf_svc::sys::esp_timer_get_time() returns microseconds since boot.
    // SAFETY: FFI call; documented as safe when ESP-IDF is initialised.
    unsafe { esp_idf_svc::sys::esp_timer_get_time() as u64 / 1000 }
}
