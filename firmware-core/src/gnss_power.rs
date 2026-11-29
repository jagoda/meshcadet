// SPDX-License-Identifier: GPL-3.0-only
//! GNSS module power/reset sequencing, standby duty-cycling and init-family
//! selection — the pure half of the Heltec V4 GNSS bring-up.
//!
//! The T-Deck Plus's GNSS module is permanently powered from the board's
//! always-on rail: it has no enable, reset or standby line to the ESP32-S3
//! (`firmware_core::board::GnssPower::AlwaysPowered`, and ADR-0014 D5 row 9
//! records the same hardware fact from the power campaign). The Heltec V4
//! does wire all three, and **until this module existed the firmware never
//! drove them** — so on that board the receiver was never powered, never
//! released from reset, and never woken, and `gps::GpsDriver` waited forever
//! on a silent UART (`FixState::NoSignal`, the GPS screen's "never").
//!
//! # Why this is a separate module
//!
//! `firmware/src/gnss_power.rs` owns three `PinDriver`s and a `FreeRtos`
//! delay; everything decided *before* the GPIO call happens here, so the
//! decisions run under `cargo test --workspace` (the firmware crate is a
//! detached cross-compiled workspace — see `Cargo.toml` — where a
//! `#[cfg(test)]` block type-checks but never executes). The split is the
//! same one `gps.rs`/`firmware_core::gps` already uses.
//!
//! # The power model (and why it is not a power cycle)
//!
//! Hold the module's enable line asserted for the whole run, and use the
//! standby line to idle it between sampling windows:
//!
//! - **Enable is the rail switch, not a duty-cycle control.** The Heltec
//!   gates module VCC through a P-channel MOSFET (`Role::GnssEn` active LOW —
//!   see `crate::board::GnssPowerLines` for the sources).
//!   Cutting it destroys the receiver's aiding state: the L76K's ephemeris /
//!   almanac / RTC live in a domain kept alive by `V_BCKP`, which this
//!   connector does not feed from the ESP32, so a VCC power-cycle means a
//!   *cold* TTFF (tens of seconds to minutes) on every wake — the driver's
//!   ~2-minute duty period would then never converge, because every window
//!   would spend its whole length cold-starting.
//! - **Standby is the hot-idle state.** Quectel L76K Hardware Design V1.0
//!   §4.2.2 defines `WAKEUP`: pulling it LOW puts the module in Standby mode,
//!   releasing it returns to Continuous mode. L76-series documentation states
//!   that leaving standby reuses "all internal aiding information like GPS
//!   time, ephemeris, last position, etc." for the fastest possible
//!   hot/warm TTFF, at ~0.5–0.6 mA instead of the ~20–30 mA of continuous
//!   acquisition/tracking. That is exactly the duty cycle the driver already
//!   runs (`GPS_ACTIVE_WINDOW_MS`/`GPS_QUIET_INTERVAL_MS`), so the standby
//!   line simply follows the window.
//! - **The T-Deck gets none of this.** No standby line exists there; the
//!   board fact is `AlwaysPowered`, [`bring_up_plan`] is empty and
//!   [`standby_write`] returns `None` for every transition. There is no code
//!   path from this module to a T-Deck GPIO.
//!
//! One consequence worth stating: no NMEA is emitted while the module is in
//! standby (Quectel L76-series Hardware Design §3.4.2). The driver does not
//! read the UART during its QUIET window either, so the two agree — but a
//! caller must not expect traffic from a module that is being held idle.
//!
//! # Sequencing and timings
//!
//! [`bring_up_plan`] is the boot-time order, expressed as data so it can be
//! asserted by a host test rather than by a comment:
//!
//! 1. reset asserted (LOW) — the module is still unpowered, and an asserted
//!    reset is the only level that cannot back-feed an unpowered receiver;
//! 2. enable asserted (LOW) — module VCC on;
//! 3. wait [`GNSS_EN_SETTLE_MS`] — rail/module power-on settle, reset held;
//! 4. standby de-asserted (HIGH) — "awake"; the GPIO is driven only now that
//!    the module has power, because the L76K's WAKEUP pin is edge triggered
//!    (Quectel L76-series Hardware Design §3.4.2's note) and driving it into
//!    an unpowered part risks phantom power through its input protection;
//! 5. wait [`GNSS_RESET_PULSE_MS`] — the datasheet minimum reset pulse
//!    (100 ms) plus margin, measured from a powered, reset-held module;
//! 6. reset de-asserted (HIGH) — release; module boots;
//! 7. wait [`GNSS_RESET_RELEASE_SETTLE_MS`] — before the first UART byte.
//!
//! The UART is opened by the caller only after this plan completes, so no
//! init command or parse can precede a powered, out-of-reset, awake module.
//!
//! Timings that are *sourced* are marked as such; the two settle values are
//! **chosen** (and marked) because neither of the two references in this tree
//! pins them — Meshtastic's Heltec V4 driver drives enable, reset and standby
//! back-to-back with no settle at all beyond a 100 ms pre-reset delay, so
//! these values are conservative relative to a known-working implementation
//! rather than derived from a datasheet number.
//!
//! # Polarity is a board fact, not a constant here
//!
//! [`crate::board::GnssPowerLines`] carries each line's
//! [`crate::board::ActiveLevel`]; this module never
//! assumes one. A board whose control-line polarity is not established is
//! `GnssPower::Unsourced`, and both [`bring_up_plan`] and [`standby_write`]
//! fail closed on it (empty plan / no write) — driving an unsourced rail is
//! how a module is left powered with its reset asserted, or off, for a whole
//! boot.
//!
//! # Module identity, and why the Heltec path listens before it speaks
//!
//! The Heltec's 8-pin GNSS connector is documented for a Quectel L76K, but
//! the accessory actually fitted varies (L76K or a CM121-class module). The
//! L76K trio of `$PCAS` commands this driver sends is CASIC/AT6558-family
//! speech; a u-blox receiver ignores it and a MediaTek-family one needs
//! `$PMTK` instead. [`heltec_init_step`] therefore encodes an escalate-only-
//! if-silent policy: listen first, and send **nothing** once a complete,
//! checksum-valid GGA/RMC sentence is already arriving. Escalation order is
//! CASIC first (the documented accessory) then the u-blox `$PUBX,40` sequence,
//! each verified by listening again — so the module's identity is *inferred
//! from its response* rather than assumed from a baud rate. The T-Deck keeps
//! its existing baud-keyed sequence byte for byte ([`legacy_init_family`]).

use crate::board::GnssPower;

/// How long the module's VCC rail is given to settle after the enable line is
/// asserted, with reset held, before anything else is driven.
///
/// **CHOSEN, not sourced.** No datasheet number in this tree bounds
/// VCC-ramp-to-usable time; Meshtastic's Heltec V4 bring-up drives enable and
/// reset back-to-back, so 100 ms is conservative relative to a known-working
/// implementation. The only cost of it being too generous is boot time.
pub const GNSS_EN_SETTLE_MS: u32 = 100;

/// Minimum reset pulse width, measured with the module powered.
///
/// **SOURCED**: Quectel `L76K_Hardware_Design` V1.0 §4.2.1 — "The module can
/// be reset by driving RESET_N low for at least 100 ms and then releasing it."
/// 120 ms keeps a 20 % margin over that minimum. (`firmware-core::gps`'s
/// Meshtastic-derived note says the same: "low for > 100 ms will reset the
/// L76K".)
pub const GNSS_RESET_PULSE_MS: u32 = 120;

/// How long the module is given after reset release before the first UART
/// byte is written.
///
/// **CHOSEN, not sourced.** The module starts emitting NMEA within about a
/// second of reset release; the UART's own listen/probe window
/// (`gps::BAUD_PROBE_WINDOW_MS`, 1.1 s) would absorb a slow starter anyway, so
/// this only avoids clocking UART traffic into a receiver that is still in its
/// own boot.
pub const GNSS_RESET_RELEASE_SETTLE_MS: u32 = 100;

/// One board-controlled GNSS line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GnssLine {
    /// Module supply gate (`board::Role::GnssEn`).
    Enable,
    /// Module reset (`board::Role::GnssRst`).
    Reset,
    /// Module standby/wake (`board::Role::GnssStandby`).
    Standby,
}

impl GnssLine {
    /// Stable spelling for the boot log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Reset => "reset",
            Self::Standby => "standby",
        }
    }

    /// The role this line is claimed as in the board table.
    pub const fn role(self) -> crate::board::Role {
        match self {
            Self::Enable => crate::board::Role::GnssEn,
            Self::Reset => crate::board::Role::GnssRst,
            Self::Standby => crate::board::Role::GnssStandby,
        }
    }
}

/// One step of the boot-time power/reset sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GnssStep {
    /// Drive `line` to `level` (`true` = HIGH).
    Drive { line: GnssLine, level: bool },
    /// Hold everything steady for `ms`.
    Wait { ms: u32 },
}

/// The boot-time power/reset sequence for `power`.
///
/// Empty when nothing may be driven: a board that wires no control line
/// ([`GnssPower::AlwaysPowered`] — the T-Deck) and one whose line levels are
/// not established ([`GnssPower::Unsourced`], the fail-closed case). An empty
/// plan means the firmware must not construct a GPIO driver at all, so "no
/// writes" is structural rather than a convention.
///
/// See the module doc's "Sequencing and timings" section for why this order,
/// and which durations are sourced.
pub fn bring_up_plan(power: GnssPower) -> Vec<GnssStep> {
    let GnssPower::Controlled(lines) = power else {
        return Vec::new();
    };
    let mut plan = Vec::with_capacity(7);

    // 1. Reset asserted while the module is still unpowered.
    if let Some(reset) = lines.reset {
        plan.push(GnssStep::Drive {
            line: GnssLine::Reset,
            level: reset.asserted(),
        });
    }
    // 2. Module VCC on.
    plan.push(GnssStep::Drive {
        line: GnssLine::Enable,
        level: lines.enable.asserted(),
    });
    // 3. Rail/module settle, reset still held.
    plan.push(GnssStep::Wait {
        ms: GNSS_EN_SETTLE_MS,
    });
    // 4. Waking line driven only now that the module has power.
    if let Some(standby) = lines.standby {
        plan.push(GnssStep::Drive {
            line: GnssLine::Standby,
            level: standby.deasserted(),
        });
    }
    if let Some(reset) = lines.reset {
        // 5. Datasheet minimum pulse is measured from a powered, reset-held
        //    module; the settle above already covers part of it, and this
        //    wait makes the total unambiguous.
        plan.push(GnssStep::Wait {
            ms: GNSS_RESET_PULSE_MS,
        });
        // 6. Release.
        plan.push(GnssStep::Drive {
            line: GnssLine::Reset,
            level: reset.deasserted(),
        });
        // 7. Let the module boot before the UART speaks.
        plan.push(GnssStep::Wait {
            ms: GNSS_RESET_RELEASE_SETTLE_MS,
        });
    }
    plan
}

/// A runtime write to the standby line.
///
/// A distinct type from [`GnssStep`] on purpose: the runtime path can only
/// ever touch standby, so re-powering or resetting a running module is
/// unrepresentable rather than merely "not done".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StandbyWrite {
    /// Level to drive (`true` = HIGH).
    pub level: bool,
}

/// The standby write that follows a duty-cycle window transition, or `None`
/// when there is nothing to do — no standby line on this board
/// ([`GnssPower::AlwaysPowered`] on the T-Deck, `None` on the R8 variant), the
/// line's levels are unsourced (fail closed), or the window state did not
/// change (the driver calls this on every transition only, but a duplicate
/// window report must not re-write the pin).
pub fn standby_write(power: GnssPower, was_sampling: bool, sampling: bool) -> Option<StandbyWrite> {
    if was_sampling == sampling {
        return None;
    }
    let GnssPower::Controlled(lines) = power else {
        return None;
    };
    let standby = lines.standby?;
    Some(StandbyWrite {
        level: if sampling {
            standby.deasserted()
        } else {
            standby.asserted()
        },
    })
}

/// What a listen-only preflight window observed on the module's UART.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NmeaPreflight {
    /// A complete, checksum-valid NMEA sentence of ANY type was captured.
    pub any_nmea: bool,
    /// A complete, checksum-valid GGA or RMC sentence — the two sentence types
    /// this driver parses — was captured.
    pub position_nmea: bool,
}

impl NmeaPreflight {
    /// Classify one capture window's raw bytes.
    pub fn from_capture(bytes: &[u8]) -> Self {
        Self {
            any_nmea: crate::gps::contains_checksum_valid_nmea(bytes),
            position_nmea: crate::gps::contains_checksum_valid_position_sentence(bytes),
        }
    }
}

/// The two init command families this driver can speak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitFamily {
    /// CASIC/AT6558 family — the L76K `$PCAS` triad
    /// ([`crate::gps::L76K_INIT_COMMANDS`]).
    Casic,
    /// u-blox family — the `$PUBX,40` sentence-enable pair
    /// ([`crate::gps::UBLOX_INIT_COMMANDS`]).
    Ublox,
}

impl InitFamily {
    /// Stable spelling for the log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Casic => "CASIC/L76K",
            Self::Ublox => "u-blox",
        }
    }

    /// The baud rate this family's commands are sent at: the L76K's default
    /// 9600 for CASIC, the u-blox default 38400 for `$PUBX`.
    pub const fn baud(self) -> u32 {
        match self {
            Self::Casic => crate::gps::GPS_BAUD_CANDIDATES[0],
            Self::Ublox => 38_400,
        }
    }

    /// The command sequence for this family (the same tables the driver has
    /// always sent — never a copy).
    pub const fn commands(self) -> &'static [&'static [u8]] {
        match self {
            Self::Casic => crate::gps::L76K_INIT_COMMANDS,
            Self::Ublox => crate::gps::UBLOX_INIT_COMMANDS,
        }
    }
}

/// What the Heltec boot-time identification should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitStep {
    /// A position sentence is already arriving: send nothing. `$PCAS` is
    /// CASIC-specific speech and this is where an unidentified receiver stops
    /// being poked at all.
    Nothing,
    /// Send this family's sequence, then listen again.
    Send(InitFamily),
    /// Both families were tried and the receiver is still silent.
    GiveUp,
}

/// The Heltec init escalation: listen first, then escalate only while silent.
///
/// `tried` is how many families have already been sent this boot (`0` at the
/// first decision). A position sentence short-circuits every stage: the
/// receiver is already emitting what this driver parses, so nothing is sent.
pub fn heltec_init_step(preflight: NmeaPreflight, tried: u8) -> InitStep {
    if preflight.position_nmea {
        return InitStep::Nothing;
    }
    match tried {
        0 => InitStep::Send(InitFamily::Casic),
        1 => InitStep::Send(InitFamily::Ublox),
        _ => InitStep::GiveUp,
    }
}

/// The T-Deck's existing init selection, unchanged: the family follows the
/// detected baud rate and the sequence is ALWAYS sent (that is the fix for the
/// real-world "receiver emits zero NMEA sentences" defect — the module's NMEA
/// output can be parked in non-volatile config).
pub fn legacy_init_family(detected_baud: u32) -> InitFamily {
    if detected_baud == crate::gps::GPS_BAUD_CANDIDATES[0] {
        InitFamily::Casic
    } else {
        InitFamily::Ublox
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{
        ActiveLevel, GnssPower, GnssPowerLines, HELTEC_V4_R2_GNSS_POWER, HELTEC_V4_R8_GNSS_POWER,
    };

    fn heltec() -> GnssPower {
        GnssPower::Controlled(HELTEC_V4_R2_GNSS_POWER)
    }

    // ── bring_up_plan: order, levels, timings ───────────────────────────────

    #[test]
    fn heltec_bring_up_plan_is_exactly_the_documented_sequence() {
        // Pinned in full: every level below IS the board fact (enable active
        // low, reset active low, standby active low = "drive HIGH to run").
        assert_eq!(
            bring_up_plan(heltec()),
            vec![
                GnssStep::Drive {
                    line: GnssLine::Reset,
                    level: false
                },
                GnssStep::Drive {
                    line: GnssLine::Enable,
                    level: false
                },
                GnssStep::Wait {
                    ms: GNSS_EN_SETTLE_MS
                },
                GnssStep::Drive {
                    line: GnssLine::Standby,
                    level: true
                },
                GnssStep::Wait {
                    ms: GNSS_RESET_PULSE_MS
                },
                GnssStep::Drive {
                    line: GnssLine::Reset,
                    level: true
                },
                GnssStep::Wait {
                    ms: GNSS_RESET_RELEASE_SETTLE_MS
                },
            ]
        );
    }

    #[test]
    fn reset_is_asserted_before_the_module_is_powered() {
        let plan = bring_up_plan(heltec());
        let reset_assert = plan
            .iter()
            .position(|s| {
                matches!(
                    s,
                    GnssStep::Drive {
                        line: GnssLine::Reset,
                        level: false
                    }
                )
            })
            .expect("reset asserted");
        let enable_assert = plan
            .iter()
            .position(|s| {
                matches!(
                    s,
                    GnssStep::Drive {
                        line: GnssLine::Enable,
                        level: false
                    }
                )
            })
            .expect("enable asserted");
        assert!(
            reset_assert < enable_assert,
            "reset must be held before power"
        );
    }

    #[test]
    fn reset_pulse_meets_the_datasheet_minimum() {
        // Sum every wait between the reset assert and the reset release: the
        // pulse the module actually sees.
        let plan = bring_up_plan(heltec());
        let mut held_ms = 0u32;
        let mut asserting = false;
        for step in &plan {
            match *step {
                GnssStep::Drive {
                    line: GnssLine::Reset,
                    level: false,
                } => asserting = true,
                GnssStep::Drive {
                    line: GnssLine::Reset,
                    level: true,
                } => {
                    assert!(asserting, "release without an assert");
                    asserting = false;
                }
                GnssStep::Wait { ms } if asserting => held_ms += ms,
                _ => {}
            }
        }
        assert!(!asserting, "plan leaves the module in reset");
        assert!(
            held_ms >= 100,
            "held {held_ms} ms, datasheet requires >= 100 ms"
        );
        assert!(held_ms >= GNSS_RESET_PULSE_MS);
    }

    #[test]
    fn plan_leaves_the_module_powered_awake_and_out_of_reset() {
        let mut enable: Option<bool> = None;
        let mut reset: Option<bool> = None;
        let mut standby: Option<bool> = None;
        for step in bring_up_plan(heltec()) {
            if let GnssStep::Drive { line, level } = step {
                match line {
                    GnssLine::Enable => enable = Some(level),
                    GnssLine::Reset => reset = Some(level),
                    GnssLine::Standby => standby = Some(level),
                }
            }
        }
        assert_eq!(
            enable,
            Some(false),
            "enable asserted (active low) = powered"
        );
        assert_eq!(
            reset,
            Some(true),
            "reset de-asserted (active low) = running"
        );
        assert_eq!(
            standby,
            Some(true),
            "standby de-asserted (active low) = awake"
        );
    }

    #[test]
    fn enable_is_asserted_once_and_never_released() {
        let enables: Vec<bool> = bring_up_plan(heltec())
            .into_iter()
            .filter_map(|s| match s {
                GnssStep::Drive {
                    line: GnssLine::Enable,
                    level,
                } => Some(level),
                _ => None,
            })
            .collect();
        assert_eq!(enables, vec![false]);
    }

    #[test]
    fn standby_is_driven_only_after_the_module_is_powered() {
        let plan = bring_up_plan(heltec());
        let enable = plan
            .iter()
            .position(|s| {
                matches!(
                    s,
                    GnssStep::Drive {
                        line: GnssLine::Enable,
                        ..
                    }
                )
            })
            .expect("enable step");
        let standby = plan
            .iter()
            .position(|s| {
                matches!(
                    s,
                    GnssStep::Drive {
                        line: GnssLine::Standby,
                        ..
                    }
                )
            })
            .expect("standby step");
        assert!(enable < standby);
        // ... and only after the power-on settle.
        let settle = plan
            .iter()
            .position(|s| matches!(s, GnssStep::Wait { .. }))
            .expect("settle step");
        assert!(settle < standby);
    }

    #[test]
    fn the_uart_is_never_spoken_to_before_the_plan_finishes() {
        // The plan is the whole contract with the caller: it contains no UART
        // step at all, and its last step is a wait, so anything the driver
        // sends comes after the module is powered, out of reset and awake.
        let plan = bring_up_plan(heltec());
        assert!(matches!(
            plan.last(),
            Some(GnssStep::Wait {
                ms: GNSS_RESET_RELEASE_SETTLE_MS
            })
        ));
    }

    #[test]
    fn reset_less_boards_get_a_plan_without_reset_or_pulse() {
        // The R8 variant drops both reset and standby; only power sequencing
        // is left.
        let plan = bring_up_plan(GnssPower::Controlled(HELTEC_V4_R8_GNSS_POWER));
        assert_eq!(
            plan,
            vec![
                GnssStep::Drive {
                    line: GnssLine::Enable,
                    level: false
                },
                GnssStep::Wait {
                    ms: GNSS_EN_SETTLE_MS
                },
            ]
        );
    }

    // ── Fail closed ─────────────────────────────────────────────────────────

    #[test]
    fn always_powered_boards_produce_no_plan_and_no_write() {
        // The T-Deck: no control line exists, so there is nothing to drive.
        let power = GnssPower::AlwaysPowered;
        assert!(bring_up_plan(power).is_empty());
        assert_eq!(standby_write(power, true, false), None);
        assert_eq!(standby_write(power, false, true), None);
    }

    #[test]
    fn unsourced_boards_fail_closed() {
        // Claimed control roles but no sourced active levels: no plan, no
        // write, in either direction.
        let power = GnssPower::Unsourced;
        assert!(bring_up_plan(power).is_empty());
        assert_eq!(standby_write(power, true, false), None);
        assert_eq!(standby_write(power, false, true), None);
    }

    // ── Duty cycle ↔ standby ────────────────────────────────────────────────

    #[test]
    fn standby_follows_the_duty_window() {
        // ACTIVE (sampling) -> awake; QUIET -> standby asserted.
        assert_eq!(
            standby_write(heltec(), true, false),
            Some(StandbyWrite { level: false }),
            "entering QUIET asserts standby (active low -> LOW)"
        );
        assert_eq!(
            standby_write(heltec(), false, true),
            Some(StandbyWrite { level: true }),
            "reopening ACTIVE de-asserts standby (active low -> HIGH)"
        );
    }

    #[test]
    fn standby_is_applied_from_the_board_fact_not_a_constant() {
        // A synthetic board whose standby line is active HIGH must invert both
        // writes. If this fails after a "simplification" of standby_write, the
        // polarity has been hard-coded again.
        let inverted = GnssPower::Controlled(GnssPowerLines {
            enable: ActiveLevel::Low,
            reset: Some(ActiveLevel::Low),
            standby: Some(ActiveLevel::High),
        });
        assert_eq!(
            standby_write(inverted, true, false),
            Some(StandbyWrite { level: true })
        );
        assert_eq!(
            standby_write(inverted, false, true),
            Some(StandbyWrite { level: false })
        );
    }

    #[test]
    fn a_window_report_with_no_transition_writes_nothing() {
        assert_eq!(standby_write(heltec(), true, true), None);
        assert_eq!(standby_write(heltec(), false, false), None);
    }

    #[test]
    fn a_board_without_a_standby_line_never_writes_one() {
        assert_eq!(
            standby_write(GnssPower::Controlled(HELTEC_V4_R8_GNSS_POWER), true, false),
            None
        );
    }

    #[test]
    fn one_full_duty_cycle_is_two_standby_writes() {
        // ACTIVE -> QUIET -> ACTIVE, as `GpsDriver::poll` drives it.
        let mut writes = Vec::new();
        let mut sampling = true;
        for next in [false, true] {
            if let Some(w) = standby_write(heltec(), sampling, next) {
                writes.push(w.level);
            }
            sampling = next;
        }
        assert_eq!(writes, vec![false, true]);
    }

    // ── Init-family selection ───────────────────────────────────────────────

    #[test]
    fn tdeck_init_family_is_still_keyed_on_baud() {
        assert_eq!(legacy_init_family(9600), InitFamily::Casic);
        assert_eq!(legacy_init_family(38400), InitFamily::Ublox);
        assert_eq!(legacy_init_family(115200), InitFamily::Ublox);
    }

    #[test]
    fn init_commands_come_from_the_existing_tables() {
        assert_eq!(InitFamily::Casic.commands(), crate::gps::L76K_INIT_COMMANDS);
        assert_eq!(
            InitFamily::Ublox.commands(),
            crate::gps::UBLOX_INIT_COMMANDS
        );
        assert_eq!(InitFamily::Casic.baud(), 9600);
        assert_eq!(InitFamily::Ublox.baud(), 38400);
    }

    #[test]
    fn heltec_sends_nothing_when_position_nmea_is_already_flowing() {
        let preflight = NmeaPreflight {
            any_nmea: true,
            position_nmea: true,
        };
        for tried in 0..3 {
            assert_eq!(heltec_init_step(preflight, tried), InitStep::Nothing);
        }
    }

    #[test]
    fn heltec_escalates_casic_then_ublox_then_gives_up() {
        let silent = NmeaPreflight::default();
        assert_eq!(
            heltec_init_step(silent, 0),
            InitStep::Send(InitFamily::Casic)
        );
        assert_eq!(
            heltec_init_step(silent, 1),
            InitStep::Send(InitFamily::Ublox)
        );
        assert_eq!(heltec_init_step(silent, 2), InitStep::GiveUp);
        assert_eq!(heltec_init_step(silent, 9), InitStep::GiveUp);
    }

    #[test]
    fn non_position_nmea_still_escalates() {
        // A receiver emitting only GSV/GSA talks, but not what the driver
        // parses: enabling GGA/RMC is exactly what the init is for.
        let partial = NmeaPreflight {
            any_nmea: true,
            position_nmea: false,
        };
        assert_eq!(
            heltec_init_step(partial, 0),
            InitStep::Send(InitFamily::Casic)
        );
    }

    #[test]
    fn preflight_classifies_real_captures() {
        // Real L76K boot burst (checksums are genuine: see
        // `firmware-core::gps`'s parser tests for the same fixtures).
        let gga = b"$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47\r\n";
        let gsa_only = b"$GPGSA,A,3,04,05,,09,12,,,24,,,,,2.5,1.3,2.1*39\r\n";
        assert_eq!(
            NmeaPreflight::from_capture(gga),
            NmeaPreflight {
                any_nmea: true,
                position_nmea: true
            }
        );
        assert_eq!(
            NmeaPreflight::from_capture(gsa_only),
            NmeaPreflight {
                any_nmea: true,
                position_nmea: false
            }
        );
        assert_eq!(
            NmeaPreflight::from_capture(b"\x80\x81\x82"),
            NmeaPreflight::default()
        );
    }
}
