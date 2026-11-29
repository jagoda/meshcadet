// SPDX-License-Identifier: GPL-3.0-only
//! Heltec WiFi LoRa 32 V4 battery-meter math — pure, host-tested.
//!
//! The T-Deck's battery model ([`crate::battery`]) is deliberately untouched
//! by this module: the Heltec has a different divider, a switched divider
//! enable, different attenuation, and a different default calibration factor.
//! Keeping the Heltec-only arithmetic here means the T-Deck's
//! `BatteryStatus` pipeline behaves identically (see this crate's
//! `BatteryStatus` tests), while the Heltec path gets its own constants and
//! unit tests.
//!
//! # Divider — from Heltec's published schematic, not an upstream guess
//!
//! Heltec's WiFi LoRa 32 V4.3 schematic (`HTIT-WB32LAF_V4.3.pdf`, block
//! "LiPo electtricity&Vext Ctrl") fits:
//!
//! - `R27 = 390 kΩ` from the switched `VBAT` node to `ADC_IN`
//! - `R28 = 100 kΩ` from `ADC_IN` to `GND`
//! - `Q5` (`AO3401A`, P-channel MOSFET) in series with the top leg, gate
//!   pulled to `VBAT` by `R23` (10 MΩ) when off and pulled low by `Q6`
//!   (`S9013`, NPN) when `ADC_Ctrl` (GPIO37) is driven HIGH through `R24`
//!   (1 kΩ).
//!
//! With the divider enabled, `V_ADC = V_BAT * 100 / (390 + 100)`, so
//! `V_BAT = 4.9 * V_ADC`. The V4.3.1 datasheet §2.2.2 separately states the
//! resistor values (`100` and `390`) but prints the formula inverted
//! (`VBAT = 100 / (100+390) * VADC_IN1`); the schematic's topology and the
//! physical reality (that inverted formula would require a 4.2 V pack to
//! produce 20.6 V at the ADC pin) confirm the schematic form.
//!
//! The divider is switched by `Q5`/`Q6`, not permanently connected: a
//! reading is valid only after GPIO37 has been HIGH long enough for the
//! gate/base network to settle (the Heltec firmware uses 10 ms, as do
//! Meshtastic and MeshCore), and GPIO37 should be returned LOW afterwards
//! to stop divider current.
//!
//! # Calibration factor
//!
//! The schematic ratio is the measurement. An optional multiplicative
//! factor (permille, 1000 = 1.000) exists as a field convenience for a
//! future NVS/diagnostic override; **the default is unity and no calibration
//! step is required for the meter to be used.** All arithmetic here is
//! integer and clamps the result to a physically plausible pack range.
//!
//! # Low-voltage TX guard
//!
//! [`TX_LOW_VOLTAGE_BLOCK_MV`] is a conservative, schematic-derived floor
//! (the existing single-cell empty cutoff). The Heltec's PA can draw
//! hundreds of milliamps; below the cutoff, transmitting is blocked rather
//! than risking a brownout mid-frame. The guard fails open while the meter is
//! still boot-settling (`BatteryLevel::Unknown`) or reports external power
//! (`charging`), so a USB-powered or just-booted device is never blocked by a
//! not-yet-valid sample.

use crate::battery::{BatteryLevel, BatteryStatus};

/// Top leg of the Heltec V4 battery-sense divider, in ohms (`R27`).
pub const HELTEC_V4_DIVIDER_TOP_OHMS: u32 = 390_000;

/// Bottom leg of the Heltec V4 battery-sense divider, in ohms (`R28`).
pub const HELTEC_V4_DIVIDER_BOTTOM_OHMS: u32 = 100_000;

/// `V_BAT / V_ADC`, in thousandths: `(390 + 100) / 100 = 4.9`.
pub const HELTEC_V4_DIVIDER_RATIO_MILLI: u32 = 4_900;

/// Unity calibration factor, in permille (1000 = 1.000×).
pub const BATTERY_CAL_DEFAULT_PERMILLE: u32 = 1_000;

/// Lowest accepted NVS calibration factor (0.500×). Values outside this
/// range are clamped rather than trusted; the factor is a convenience, not a
/// way to turn a broken divider into a plausible-looking number.
pub const BATTERY_CAL_MIN_PERMILLE: u32 = 500;

/// Highest accepted NVS calibration factor (2.000×).
pub const BATTERY_CAL_MAX_PERMILLE: u32 = 2_000;

/// Upper plausibility bound for a reported single-cell pack voltage. The
/// ESP32-S3's 2.5 dB attenuation tops out around 1.1 V at the ADC pin, which
/// a 4.9× divider maps to ~5.39 V; 6.0 V leaves headroom for ADC
/// calibration overshoot while still refusing to report a nonsensical
/// multi-cell/telemetry-corrupt value.
pub const BATTERY_PACK_MAX_PLAUSIBLE_MV: u32 = 6_000;

/// Blocking TX floor for the Heltec, in millivolts. This is the same 3.3 V
/// single-cell empty cutoff the T-Deck's percent curve uses, i.e. well below
/// the Li-ion knee (~3.5 V) and above the board's regulator dropout. Only
/// applied once the meter has boot-settled and is not reporting external
/// power; see [`tx_voltage_allows`].
pub const TX_LOW_VOLTAGE_BLOCK_MV: u32 = 3_300;

/// Clamp a calibration factor into [`BATTERY_CAL_MIN_PERMILLE`] ..
/// [`BATTERY_CAL_MAX_PERMILLE`].
fn clamp_cal_permille(cal_permille: u32) -> u32 {
    cal_permille.clamp(BATTERY_CAL_MIN_PERMILLE, BATTERY_CAL_MAX_PERMILLE)
}

/// Apply a multiplicative calibration factor to a computed pack voltage.
///
/// `cal_permille` is a factor in thousandths: 1000 = no change, 1050 =
/// +5%, 950 = −5%. Rounded to the nearest millivolt, with the factor clamped
/// to the accepted range first.
pub fn apply_battery_cal_permille(pack_mv: u32, cal_permille: u32) -> u32 {
    let cal = clamp_cal_permille(cal_permille) as u64;
    ((pack_mv as u64 * cal + 500) / 1_000) as u32
}

/// Convert one averaged ADC-pin reading (millivolts) to pack millivolts
/// through the schematic divider, then apply the optional calibration factor
/// and clamp to [`BATTERY_PACK_MAX_PLAUSIBLE_MV`].
///
/// The divider is linear through the origin, so a single multiplicative
/// factor is the complete correction for any residual gain error.
pub fn heltec_pack_mv_from_adc(raw_adc_mv: u32, cal_permille: u32) -> u32 {
    let nominal = ((raw_adc_mv as u64 * HELTEC_V4_DIVIDER_RATIO_MILLI as u64 + 500) / 1_000) as u32;
    apply_battery_cal_permille(nominal, cal_permille).min(BATTERY_PACK_MAX_PLAUSIBLE_MV)
}

/// Whether the current battery status permits a transmit.
///
/// Fail-open cases:
/// - `charging` (external power is present; the voltage read is not a
///   resting-pack measurement and the board is not at risk of a battery
///   brownout), and
/// - `BatteryLevel::Unknown` (the first peak-hold window has not closed yet,
///   or the ADC has not produced a usable sample; a boot-time sag must not
///   refuse the very first transmission).
///
/// Otherwise the resting pack voltage (`held_raw_mv`, the same basis percent
/// and level use) must be at or above [`TX_LOW_VOLTAGE_BLOCK_MV`].
pub fn tx_voltage_allows(status: &BatteryStatus) -> bool {
    if status.charging || status.level == BatteryLevel::Unknown {
        return true;
    }
    status.held_raw_mv >= TX_LOW_VOLTAGE_BLOCK_MV
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(held_raw_mv: u32, charging: bool, level: BatteryLevel) -> BatteryStatus {
        BatteryStatus {
            held_raw_mv,
            charging,
            level,
            ..BatteryStatus::unknown()
        }
    }

    #[test]
    fn divider_ratio_is_the_schematic_ratio() {
        assert_eq!(
            HELTEC_V4_DIVIDER_RATIO_MILLI,
            (HELTEC_V4_DIVIDER_TOP_OHMS + HELTEC_V4_DIVIDER_BOTTOM_OHMS) * 1_000
                / HELTEC_V4_DIVIDER_BOTTOM_OHMS
        );
    }

    #[test]
    fn full_cell_adc_reading_maps_to_full_pack() {
        // 4.2 V / 4.9 = 857.14 mV at the ADC pin; the integer sample is 857.
        assert_eq!(
            heltec_pack_mv_from_adc(857, BATTERY_CAL_DEFAULT_PERMILLE),
            4_199
        );
        // One ADC count higher is ~5 mV of pack voltage.
        assert_eq!(
            heltec_pack_mv_from_adc(858, BATTERY_CAL_DEFAULT_PERMILLE),
            4_204
        );
    }

    #[test]
    fn empty_cell_adc_reading_maps_to_empty_pack() {
        // 3.3 V / 4.9 = 673.47 mV; 3.0 V / 4.9 = 612.24 mV.
        assert_eq!(
            heltec_pack_mv_from_adc(673, BATTERY_CAL_DEFAULT_PERMILLE),
            3_298
        );
        assert_eq!(
            heltec_pack_mv_from_adc(612, BATTERY_CAL_DEFAULT_PERMILLE),
            2_999
        );
    }

    #[test]
    fn unity_factor_is_the_default() {
        assert_eq!(BATTERY_CAL_DEFAULT_PERMILLE, 1_000);
        assert_eq!(apply_battery_cal_permille(4_000, 1_000), 4_000);
    }

    #[test]
    fn calibration_factor_scales_multiplicatively() {
        assert_eq!(apply_battery_cal_permille(4_000, 1_050), 4_200);
        assert_eq!(apply_battery_cal_permille(4_000, 950), 3_800);
        assert_eq!(apply_battery_cal_permille(4_199, 1_015), 4_262);
    }

    #[test]
    fn calibration_factor_is_clamped_to_the_accepted_range() {
        assert_eq!(apply_battery_cal_permille(4_000, 0), 2_000);
        assert_eq!(
            apply_battery_cal_permille(4_000, BATTERY_CAL_MIN_PERMILLE - 1),
            2_000
        );
        assert_eq!(apply_battery_cal_permille(4_000, u32::MAX), 8_000);
    }

    #[test]
    fn pack_voltage_is_clamped_to_plausible_range() {
        assert_eq!(
            heltec_pack_mv_from_adc(u32::MAX, BATTERY_CAL_DEFAULT_PERMILLE),
            BATTERY_PACK_MAX_PLAUSIBLE_MV
        );
        // The 2.5 dB ADC's top of range (~1.1 V) maps to ~5.39 V, inside the
        // plausibility clamp — a genuinely over-voltage rail is still shown.
        assert_eq!(
            heltec_pack_mv_from_adc(1_100, BATTERY_CAL_DEFAULT_PERMILLE),
            5_390
        );
    }

    #[test]
    fn tx_guard_fails_open_while_booting_or_on_external_power() {
        assert!(tx_voltage_allows(&status(0, false, BatteryLevel::Unknown)));
        assert!(tx_voltage_allows(&status(
            2_500,
            true,
            BatteryLevel::Charging
        )));
    }

    #[test]
    fn tx_guard_blocks_only_below_the_empty_cutoff() {
        assert!(!tx_voltage_allows(&status(
            TX_LOW_VOLTAGE_BLOCK_MV - 1,
            false,
            BatteryLevel::Low
        )));
        assert!(tx_voltage_allows(&status(
            TX_LOW_VOLTAGE_BLOCK_MV,
            false,
            BatteryLevel::Low
        )));
        assert!(tx_voltage_allows(&status(4_000, false, BatteryLevel::Full)));
    }
}
