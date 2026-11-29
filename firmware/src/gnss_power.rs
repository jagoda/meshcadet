// SPDX-License-Identifier: GPL-3.0-only
//! Hardware half of [`firmware_core::gnss_power`]: owns the GNSS module's
//! enable / reset / standby `PinDriver`s and executes the pure plans that
//! module decides.
//!
//! # Why the decisions are not here
//!
//! Same split as `gps.rs`/`firmware_core::gps`: this crate is a detached
//! cross-compiled workspace (`Cargo.toml`'s doc comment), so a `#[cfg(test)]`
//! block written here type-checks but never runs. Everything that can be
//! decided without touching a pin — the sequence order, the levels derived from
//! the board's sourced polarity, the reset-pulse duration, the standby
//! mapping across duty-cycle windows, the fail-closed rule, the init-family
//! escalation — lives in `firmware_core::gnss_power` and is covered by host
//! tests. This module is the `PinDriver` + `FreeRtos::delay_ms` executor, and
//! it is deliberately too small to contain a decision.
//!
//! # Fail closed
//!
//! [`GnssPowerControl::bring_up`] constructs **no** `PinDriver` unless the
//! board fact is [`GnssPower::Controlled`]. On [`GnssPower::AlwaysPowered`]
//! (the T-Deck Plus — no such lines exist) and on [`GnssPower::Unsourced`]
//! (lines claimed, polarity not established) it returns `Ok(None)` after
//! logging, so "the T-Deck gains no GPIO writes" and "an unsourced rail is
//! never driven" are the same code path — they cannot drift apart.
//!
//! Configuring a GPIO as an output is itself a write: `PinDriver::output`
//! drives the pad LOW at configuration time. On an active-low enable line that
//! is "power on" and on an active-low reset line that is "held in reset", which
//! is exactly why constructing a driver without knowing the polarity would be
//! dangerous rather than merely useless.

use esp_idf_hal::delay::FreeRtos;
use esp_idf_hal::gpio::{Output, PinDriver};
use esp_idf_hal::sys::EspError;
use firmware_core::board::ActiveLevel;
use firmware_core::board::{GnssPower, GnssPowerLines, Role};
use firmware_core::gnss_power::{
    bring_up_plan, standby_write, GnssLine, GnssStep, StandbyWrite, GNSS_RESET_PULSE_MS,
};

use crate::board_pins;

/// A level as the boot log spells it.
fn level_str(level: bool) -> &'static str {
    if level {
        "HIGH"
    } else {
        "LOW"
    }
}

/// The GNSS module's control lines, driven for the lifetime of the run.
///
/// Held by [`crate::gps::GpsDriver`] so the standby line can follow the
/// driver's ACTIVE/QUIET windows. The enable and reset lines are driven once,
/// in [`GnssPowerControl::bring_up`], and never again — the type exposes no
/// method that can reach them.
pub struct GnssPowerControl {
    /// The board fact this executor was built from. Kept so the runtime
    /// standby mapping is re-derived from the same sourced polarity the boot
    /// sequence used, instead of a second copy of the levels.
    lines: GnssPowerLines,
    /// Module supply gate. Never written after bring-up.
    _enable: PinDriver<'static, Output>,
    /// Module reset. Never written after bring-up.
    _reset: Option<PinDriver<'static, Output>>,
    /// Module standby/wake — the only line the runtime path may touch.
    standby: Option<PinDriver<'static, Output>>,
}

impl GnssPowerControl {
    /// Run the board's boot-time power/reset sequence, returning the still-held
    /// line drivers — or `None` when this board must not be driven at all.
    ///
    /// Call this **before** the GNSS UART is opened: the sequence's contract
    /// ([`bring_up_plan`]) is that nothing speaks UART until it returns, and
    /// that it returns with the module powered, out of reset and awake.
    pub fn bring_up(power: GnssPower) -> Result<Option<Self>, EspError> {
        let plan = bring_up_plan(power);
        if plan.is_empty() {
            match power {
                GnssPower::AlwaysPowered => log::info!(
                    "GNSS: power — this board wires no enable/reset/standby line ({}); \
                     the module runs from board power-up and no GPIO is driven",
                    power.as_str(),
                ),
                GnssPower::Unsourced => log::error!(
                    "GNSS: power — FAIL CLOSED ({}): the claim table assigns GNSS control \
                     roles but their active levels are not sourced, so NO GPIO is driven. \
                     Record the polarity in firmware_core::board::sourced_gnss_lines() \
                     before expecting the receiver to run",
                    power.as_str(),
                ),
                // `bring_up_plan` is non-empty for every `Controlled` board.
                GnssPower::Controlled(_) => {
                    log::error!(
                        "GNSS: power — internal inconsistency: controlled board has an empty \
                         sequence; driving nothing (fail closed)"
                    );
                }
            }
            return Ok(None);
        }
        let GnssPower::Controlled(lines) = power else {
            return Ok(None);
        };

        // Pin construction ORDER is part of the sequence, because
        // `PinDriver::output` drives the pad LOW as it configures it:
        //
        //   1. reset   → LOW = held in reset, module still unpowered (nothing
        //                to back-feed: 0 V into an unpowered input);
        //   2. enable  → LOW = powered (P-channel gate, active low);
        //   3. standby → LOW momentarily, then the plan drives it to "awake"
        //                (HIGH). Created third on purpose: the module is by now
        //                powered but in reset, the one state in which the
        //                L76K's edge-triggered WAKEUP cannot act on that
        //                momentary LOW (Quectel L76-series Hardware Design
        //                §3.4.2 recommends leaving the wake line undriven until
        //                the module is up).
        let mut reset = match lines.reset {
            Some(_) => Some(board_pins::output(Role::GnssRst)?),
            None => None,
        };
        let mut enable = board_pins::output(Role::GnssEn)?;
        let mut standby = match lines.standby {
            Some(_) => Some(board_pins::output(Role::GnssStandby)?),
            None => None,
        };

        log::info!(
            "GNSS: power — sequencing module: enable=gpio{} ({}), reset={}, standby={}; \
             reset pulse {}ms (datasheet minimum 100ms)",
            board_pins::gpio(Role::GnssEn),
            lines.enable.as_str(),
            describe(Role::GnssRst, lines.reset),
            describe(Role::GnssStandby, lines.standby),
            GNSS_RESET_PULSE_MS,
        );

        for step in plan {
            match step {
                GnssStep::Drive { line, level } => {
                    match line {
                        GnssLine::Enable => enable.set_level(level.into())?,
                        GnssLine::Reset => {
                            if let Some(pin) = reset.as_mut() {
                                pin.set_level(level.into())?;
                            }
                        }
                        GnssLine::Standby => {
                            if let Some(pin) = standby.as_mut() {
                                pin.set_level(level.into())?;
                            }
                        }
                    }
                    log::info!(
                        "GNSS: power — {} = {} (gpio{})",
                        line.as_str(),
                        level_str(level),
                        board_pins::gpio(line.role()),
                    );
                }
                GnssStep::Wait { ms } => {
                    log::info!("GNSS: power — settling {}ms", ms);
                    FreeRtos::delay_ms(ms);
                }
            }
        }

        log::info!("GNSS: power — module powered, out of reset, awake; UART may now be opened");

        Ok(Some(Self {
            lines,
            _enable: enable,
            _reset: reset,
            standby,
        }))
    }

    /// Follow a duty-cycle window transition with the standby line.
    ///
    /// Called on every ACTIVE↔QUIET transition (never on a steady-state poll),
    /// so a duplicate window report cannot re-write the pin
    /// ([`standby_write`] returns `None` when `was_sampling == sampling`).
    /// A board with no standby line is a no-op, and the T-Deck never reaches
    /// this type at all (it holds `None`).
    pub fn set_sampling(&mut self, was_sampling: bool, sampling: bool) {
        let Some(StandbyWrite { level }) =
            standby_write(GnssPower::Controlled(self.lines), was_sampling, sampling)
        else {
            return;
        };
        let Some(pin) = self.standby.as_mut() else {
            return;
        };
        if let Err(e) = pin.set_level(level.into()) {
            log::warn!(
                "GNSS: standby — failed to drive gpio{} {} ({:?}); module stays in its \
                 previous power state",
                board_pins::gpio(Role::GnssStandby),
                level_str(level),
                e,
            );
            return;
        }
        log::info!(
            "GNSS: standby — module {} (gpio{}={})",
            if sampling {
                "awake — sampling window open"
            } else {
                "idle (standby) for the quiet window"
            },
            board_pins::gpio(Role::GnssStandby),
            level_str(level),
        );
    }
}

/// Format one line's declaration for the boot log, or `n/a` when the board
/// does not wire it.
fn describe(role: Role, level: Option<ActiveLevel>) -> String {
    match level {
        Some(level) => format!("gpio{} ({})", board_pins::gpio(role), level.as_str()),
        None => String::from("n/a"),
    }
}
