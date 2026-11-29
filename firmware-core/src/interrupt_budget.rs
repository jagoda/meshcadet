// SPDX-License-Identifier: GPL-3.0-only
//! Board interrupt-budget ledger: which CPU interrupt lines this firmware's
//! boot consumes, in boot order, and how many are left.
//!
//! # Why this exists
//!
//! The ESP32-S3 has **32 CPU interrupt lines**, but only a small number of
//! them are usable for an ordinary (non-shared, level-triggered, C-callable)
//! peripheral ISR at priority 1–3 — what ESP-IDF calls `ESP_INTR_FLAG_LOWMED`
//! and what every driver in this firmware asks for when it passes `0` as its
//! interrupt flags. ESP-IDF hands those lines out from
//! `components/esp_hw_support/intr_alloc.c`'s `get_available_int`, which
//! selects the lowest-numbered usable line with the lowest priority, and
//! **returns `ESP_ERR_NOT_FOUND` once the pool is empty** — there is no
//! cruising altitude, the next allocation simply fails.
//!
//! That is how a fix for a DIO1 logging/IRQ storm took the whole board down:
//! moving the GPIO ISR service install from "first DIO1 wait" to
//! `Radio::init` moved a `LOWMED` allocation *ahead of* the GNSS UART1 driver
//! install. On the Heltec V4 the pool was already at 10/11 by then, so the
//! GPIO service took the last line and `uart_driver_install` failed with
//! `No free interrupt inputs for UART1 interrupt (flags 0xE)` → fatal
//! `ESP_ERR_NOT_FOUND`. Nothing in the type system, and nothing on the host,
//! noticed; it was found on a bench.
//!
//! This module makes the arithmetic explicit and executable:
//!
//! - [`S3_INTR_LINES`] transcribes ESP-IDF v5.2.2's `intr_desc_table`
//!   (`components/esp_hw_support/cpu.c`, the `SOC_CPU_CORES_NUM == 1`
//!   variant, which is what `esp32s3` compiles).
//! - [`simulate`] runs `get_available_int`'s selection rule over an ordered
//!   list of [`Consumer`]s and reports either the line each one got or the
//!   request that found no free line.
//! - [`heltec_v4_core0`] / [`t_deck_plus_core0`] are this firmware's actual
//!   boot-order ledgers for both boards, and the tests pin the headroom at
//!   the end of boot plus the regression itself (the pre-fix order fails at
//!   UART1, exactly as the field log said).
//!
//! # The rule this module exists to enforce
//!
//! **A new `LOWMED` interrupt consumer on core 0 is not free.** Add it to the
//! board ledger, run the tests, and if the plan no longer fits, free a line
//! (or move the consumer to core 1) *before* flashing. The ledger is a
//! prefix of the boot path: it lists every interrupt allocation up to the last
//! one, in the order `firmware/src/main.rs::run` performs them.
//!
//! # What is NOT here
//!
//! Interrupts that do not come from `esp_intr_alloc` do not use these lines
//! and are deliberately absent: the interrupt WDT and cache-error interrupts
//! are routed straight to reserved CPU lines (`esp_cpu_intr_set_handler`), the
//! RTC/NMI lines are reserved outright, and the WiFi/BT/ethernet stacks (which
//! would each claim several lines) are not part of either board's feature set.
//! Nor is anything that only *registers a handler on the already-installed
//! GPIO ISR service* (`gpio_isr_handler_add` for a second pin) — that shares
//! the one line the service already owns.

/// Which core an interrupt is allocated on.
///
/// ESP-IDF allocates on the core that *calls* `esp_intr_alloc` ("The
/// interrupt will always be allocated on the core that runs this function",
/// `api-reference/system/intr_alloc.html`, v5.2.2), and the free/busy state
/// is per core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Core {
    /// Core 0 — the IDF main task, `main::run`, and the dispatcher/radio task
    /// (ADR-0012).
    Core0,
    /// Core 1 — the UI task and anything it constructs.
    Core1,
}

impl Core {
    /// How many `LOWMED` non-shared level-triggered CPU interrupt lines this
    /// core can hand out.
    pub const fn lowmed_lines(self) -> usize {
        let mut n = 0;
        let mut i = 0;
        while i < S3_INTR_LINES.len() {
            if S3_INTR_LINES[i].usable_lowmed(self) {
                n += 1;
            }
            i += 1;
        }
        n
    }
}

/// One row of ESP-IDF's `intr_desc_table` for the ESP32-S3.
///
/// Transcribed from ESP-IDF **v5.2.2** (the version pinned in
/// `firmware/.cargo/config.toml`), `components/esp_hw_support/cpu.c`, the
/// `#if SOC_CPU_CORES_NUM > 1` table (the S3 is dual-core, so this is the
/// variant it compiles) — the *per-core* `flags` column is why a line can be
/// free on core 1 and reserved on core 0.
#[derive(Clone, Copy, Debug)]
pub struct IntrLine {
    /// CPU interrupt number (`intno`), the index into the table.
    pub intno: u8,
    /// Xtensa interrupt level this line is wired to.
    pub level: u8,
    /// `true` for `ESP_CPU_INTR_TYPE_LEVEL`, `false` for
    /// `ESP_CPU_INTR_TYPE_EDGE`/`ESP_CPU_INTR_TYPE_NA`.
    pub level_triggered: bool,
    /// `ESP_CPU_INTR_DESC_FLAG_RESVD` on core 0.
    pub resvd_core0: bool,
    /// `ESP_CPU_INTR_DESC_FLAG_RESVD` on core 1.
    pub resvd_core1: bool,
    /// `ESP_CPU_INTR_DESC_FLAG_SPECIAL` (timer/special-function lines, only
    /// reachable by a forced allocation).
    pub special: bool,
}

impl IntrLine {
    /// Whether a plain `esp_intr_alloc(source, 0, ...)` — i.e. `LOWMED`,
    /// non-shared, level-triggered, no forced intno — may take this line.
    pub const fn usable_lowmed(&self, core: Core) -> bool {
        if self.special || !self.level_triggered {
            return false;
        }
        // `ESP_INTR_FLAG_LOWMED` = `ESP_INTR_FLAG_LEVEL1 | LEVEL2 | LEVEL3`
        // = bits 1..=3 of the flags word, matched against `priority`.
        if self.level != 1 && self.level != 2 && self.level != 3 {
            return false;
        }
        !match core {
            Core::Core0 => self.resvd_core0,
            Core::Core1 => self.resvd_core1,
        }
    }
}

/// The ESP32-S3's 32 CPU interrupt lines as `get_available_int` sees them.
///
/// See [`IntrLine`] for the source. Rows are `(intno, level, level_triggered,
/// resvd_core0, resvd_core1, special)`.
pub const S3_INTR_LINES: [IntrLine; 32] = {
    const fn l(
        intno: u8,
        level: u8,
        level_triggered: bool,
        resvd_core0: bool,
        resvd_core1: bool,
        special: bool,
    ) -> IntrLine {
        IntrLine {
            intno,
            level,
            level_triggered,
            resvd_core0,
            resvd_core1,
            special,
        }
    }
    [
        l(0, 1, true, true, true, false),     // 0  reserved (both cores)
        l(1, 1, true, true, true, false),     // 1  reserved (both cores)
        l(2, 1, true, false, false, false),   // 2  free, level 1
        l(3, 1, true, false, false, false),   // 3  free, level 1
        l(4, 1, true, true, false, false),    // 4  reserved on core 0 only
        l(5, 1, true, true, true, false),     // 5  reserved (both cores)
        l(6, 1, false, false, false, true),   // 6  special (timer)
        l(7, 1, false, false, false, true),   // 7  special (timer)
        l(8, 1, true, true, true, false),     // 8  reserved (both cores)
        l(9, 1, true, false, false, false),   // 9  free, level 1
        l(10, 1, false, false, false, false), // 10 free, EDGE level 1
        l(11, 3, false, false, false, true),  // 11 special
        l(12, 1, true, false, false, false),  // 12 free, level 1
        l(13, 1, true, false, false, false),  // 13 free, level 1
        l(14, 7, true, true, true, false),    // 14 NMI, reserved
        l(15, 3, false, false, false, true),  // 15 special
        l(16, 5, false, false, false, true),  // 16 special
        l(17, 1, true, false, false, false),  // 17 free, level 1
        l(18, 1, true, false, false, false),  // 18 free, level 1
        l(19, 2, true, false, false, false),  // 19 free, level 2
        l(20, 2, true, false, false, false),  // 20 free, level 2
        l(21, 2, true, false, false, false),  // 21 free, level 2
        l(22, 3, false, true, false, false),  // 22 EDGE level 3, reserved on core 0
        l(23, 3, true, false, false, false),  // 23 free, level 3
        l(24, 4, true, true, false, false),   // 24 reserved on core 0 only
        l(25, 4, true, true, true, false),    // 25 reserved
        l(26, 5, true, false, false, false),  // 26 free, level 5 (not LOWMED)
        l(27, 3, true, true, true, false),    // 27 reserved
        l(28, 4, false, false, false, false), // 28 free, EDGE level 4
        l(29, 3, false, false, false, true),  // 29 special
        l(30, 4, false, true, true, false),   // 30 EDGE level 4, reserved
        l(31, 5, true, true, true, false),    // 31 reserved
    ]
};

/// One `esp_intr_alloc(source, 0, ...)` request in boot order.
#[derive(Clone, Copy, Debug)]
pub struct Consumer {
    /// Short subsystem name — the same label ESP-IDF's own error message uses
    /// (`No free interrupt inputs for <name> interrupt`).
    pub what: &'static str,
    /// Where the allocation happens: `"file:line — function"`, or the IDF
    /// function when the site is inside ESP-IDF.
    pub site: &'static str,
}

/// A successful allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Allocation {
    /// Index into the plan.
    pub request: usize,
    /// The subsystem that requested it.
    pub what: &'static str,
    /// The CPU interrupt number it was given.
    pub intno: u8,
    /// The Xtensa interrupt level it runs at.
    pub level: u8,
}

/// The plan did not fit: request `request` (`what`) found no free line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exhausted {
    /// Index into the plan of the request that failed.
    pub request: usize,
    /// Its subsystem name.
    pub what: &'static str,
    /// Its allocation site.
    pub site: &'static str,
    /// How many lines were free when it ran (0).
    pub free_before: usize,
}

/// Run `get_available_int`'s rule over `plan` on `core`.
///
/// Mirrors ESP-IDF v5.2.2 exactly for this restricted case (non-shared,
/// level-triggered, `LOWMED`): walk the 32 lines, keep the usable one with the
/// lowest priority number, ties broken by the lowest interrupt number, and
/// fail on the first request that finds none.
pub fn simulate(core: Core, plan: &[Consumer]) -> Result<Vec<Allocation>, Exhausted> {
    let mut used = [false; 32];
    let mut out = Vec::with_capacity(plan.len());
    for (request, consumer) in plan.iter().enumerate() {
        let picked = S3_INTR_LINES
            .iter()
            .filter(|line| line.usable_lowmed(core) && !used[line.intno as usize])
            // `get_available_int` prefers the lowest priority *number*; `iter`
            // order over the table is intno order, so a strict `<` keeps the
            // first (lowest-intno) line of equal priority — the same tie-break
            // ESP-IDF's `bestPriority > intr_desc.priority` comparison makes.
            .min_by_key(|line| line.level);
        match picked {
            Some(line) => {
                used[line.intno as usize] = true;
                out.push(Allocation {
                    request,
                    what: consumer.what,
                    intno: line.intno,
                    level: line.level,
                });
            }
            None => {
                return Err(Exhausted {
                    request,
                    what: consumer.what,
                    site: consumer.site,
                    free_before: S3_INTR_LINES
                        .iter()
                        .filter(|line| line.usable_lowmed(core) && !used[line.intno as usize])
                        .count(),
                })
            }
        }
    }
    Ok(out)
}

/// How many `LOWMED` lines `core` has left after `plan` runs.
///
/// Panics if the plan does not fit — callers in this module are the tests, and
/// a non-fitting plan is the state this module exists to make loud.
pub fn free_after(core: Core, plan: &[Consumer]) -> usize {
    simulate(core, plan).expect("ledger plan must fit; see the failing test");
    core.lowmed_lines() - plan.len()
}

// ── The ledgers ──────────────────────────────────────────────────────────────

/// IDF startup allocations on core 0, before `app_main`/`main::run`.
///
/// Five `LOWMED` allocations, in this order, from ESP-IDF v5.2.2:
/// `esp_timer` (SYSTIMER_TARGET2, level 1), the task WDT
/// (`esp_task_wdt_impl_timer_allocate` → TG0 WDT — the timergroup
/// implementation, because `CONFIG_ESP_TASK_WDT_USE_ESP_TIMER` is not set),
/// brownout (`rtc_isr_register` → LP_RTC_TIMER), the cross-core interrupt
/// (FROM_CPU_INTR0), and the FreeRTOS systick (SYSTIMER_TARGET0, level 1,
/// `vSystimerSetup`).
pub const IDF_STARTUP_CORE0: &[Consumer] = &[
    Consumer {
        what: "esp_timer",
        site: "IDF esp_timer_impl_systimer.c:esp_timer_impl_init (SYSTIMER_TARGET2)",
    },
    Consumer {
        what: "task-wdt",
        site: "IDF task_wdt_impl_timergroup.c:esp_task_wdt_impl_timer_allocate (TG0 WDT)",
    },
    Consumer {
        what: "brownout",
        site: "IDF brownout.c:esp_brownout_init -> rtc_isr_register (LP_RTC_TIMER)",
    },
    Consumer {
        what: "crosscore",
        site: "IDF crosscore_int.c:esp_crosscore_int_init (FROM_CPU_INTR0)",
    },
    Consumer {
        what: "systick",
        site: "IDF port_systick.c:vSystimerSetup (SYSTIMER_TARGET0)",
    },
];

/// Heltec V4 (`--features board-heltec-v4`, TFT-kit panel) core-0 ledger, in
/// boot order, as built by the **fixed** ordering.
///
/// `main::run` steps: USB-Serial-JTAG driver (step 1.5), SPI2 (5a),
/// I2C0 touch (UI block), SPI3 LCD bus (UI block), the GNSS UART1 (step 6),
/// and then the DIO1 GPIO ISR service on the radio's first blocking wait.
///
/// Note what is *absent*: the piezo buzzer's LEDC channel. `esp-idf-hal`'s
/// `LedcDriver::new` installs the LEDC fade ISR unconditionally
/// (`ledc_fade_func_install(0)`), which is one `LOWMED` line — and this
/// firmware never fades a duty cycle. `ui/heltec_buzzer.rs` now configures the
/// channel through the raw IDF calls instead, and that freed line is exactly
/// what lets the DIO1 interrupt and UART1 both fit.
pub const HELTEC_V4_CORE0: &[Consumer] = &[
    IDF_STARTUP_CORE0[0],
    IDF_STARTUP_CORE0[1],
    IDF_STARTUP_CORE0[2],
    IDF_STARTUP_CORE0[3],
    IDF_STARTUP_CORE0[4],
    Consumer {
        what: "USB-Serial-JTAG",
        site: "main.rs:746 usb_serial_jtag_driver_install",
    },
    Consumer {
        what: "SPI2",
        site: "main.rs:919 SpiDriver::new(spi2) -> spi_master_init_driver",
    },
    Consumer {
        what: "I2C0",
        site: "main.rs:1020 I2cDriver::new(peripherals.i2c0)",
    },
    Consumer {
        what: "SPI3",
        site: "main.rs:1049 SpiDriver::new(spi3) -> spi_master_init_driver",
    },
    Consumer {
        what: "UART1",
        site: "main.rs:1937 UartDriver::new(peripherals.uart1)",
    },
    Consumer {
        what: "GPIO",
        site: "radio.rs GpioDio1Wait::prepare_to_block (first blocking wait)",
    },
];

/// The **regression's** Heltec core-0 order: the GPIO ISR service installed in
/// `Radio::init` (commit `dba0b45`), i.e. before the GNSS UART1.
///
/// Reproduces the field failure: `UART1` is the 12th `LOWMED` request and
/// ESP-IDF logs `No free interrupt inputs for UART1 interrupt (flags 0xE)`,
/// `uart_driver_install` returns `ESP_ERR_NOT_FOUND`, and `main::run` aborts.
pub const HELTEC_V4_CORE0_PRE_FIX: &[Consumer] = &[
    IDF_STARTUP_CORE0[0],
    IDF_STARTUP_CORE0[1],
    IDF_STARTUP_CORE0[2],
    IDF_STARTUP_CORE0[3],
    IDF_STARTUP_CORE0[4],
    Consumer {
        what: "USB-Serial-JTAG",
        site: "main.rs:746 usb_serial_jtag_driver_install",
    },
    Consumer {
        what: "SPI2",
        site: "main.rs:919 SpiDriver::new(spi2) -> spi_master_init_driver",
    },
    Consumer {
        what: "I2C0",
        site: "main.rs:1020 I2cDriver::new(peripherals.i2c0)",
    },
    Consumer {
        what: "SPI3",
        site: "main.rs:1049 SpiDriver::new(spi3) -> spi_master_init_driver",
    },
    Consumer {
        what: "LEDC",
        site: "ui/heltec_buzzer.rs:150 LedcDriver::new -> ledc_fade_func_install(0)",
    },
    Consumer {
        what: "GPIO",
        site: "radio.rs Radio::init -> GpioDio1Wait::new",
    },
    Consumer {
        what: "UART1",
        site: "main.rs:1937 UartDriver::new(peripherals.uart1)",
    },
];

/// T-Deck Plus core-0 ledger, in boot order.
///
/// One fewer consumer than the Heltec V4: the LCD shares SPI2 with the radio,
/// so there is no second SPI host. The I2S buzzer's GDMA interrupt takes the
/// place of the Heltec's SPI3 line. The backlight's LEDC fade ISR is
/// installed on **core 1** (`ui/display.rs`'s `TDeckDisplay::new`, which runs
/// on the UI task), so it does not appear here.
pub const T_DECK_PLUS_CORE0: &[Consumer] = &[
    IDF_STARTUP_CORE0[0],
    IDF_STARTUP_CORE0[1],
    IDF_STARTUP_CORE0[2],
    IDF_STARTUP_CORE0[3],
    IDF_STARTUP_CORE0[4],
    Consumer {
        what: "USB-Serial-JTAG",
        site: "main.rs:746 usb_serial_jtag_driver_install",
    },
    Consumer {
        what: "SPI2",
        site: "main.rs:919 SpiDriver::new(spi2) -> spi_master_init_driver",
    },
    Consumer {
        what: "I2C1",
        site: "main.rs:1010 I2cDriver::new(peripherals.i2c1)",
    },
    Consumer {
        what: "I2S/GDMA",
        site: "ui/mod.rs BuzzerDriver::new -> gdma_register_tx_event_callbacks",
    },
    Consumer {
        what: "UART1",
        site: "main.rs:1937 UartDriver::new(peripherals.uart1)",
    },
    Consumer {
        what: "GPIO",
        site: "radio.rs GpioDio1Wait::prepare_to_block (first blocking wait)",
    },
];

/// T-Deck Plus core-1 ledger: what the UI task itself allocates.
///
/// The UI task (`ui_task.rs`'s `spawn`) constructs the backlight `LedcDriver`
/// during display bring-up, which is the only `LOWMED` allocation on that
/// core besides the two IDF startup lines it also owns.
pub const T_DECK_PLUS_CORE1: &[Consumer] = &[
    Consumer {
        what: "crosscore",
        site: "IDF crosscore_int.c:esp_crosscore_int_init (FROM_CPU_INTR1)",
    },
    Consumer {
        what: "systick",
        site: "IDF port_systick.c:vSystimerSetup (SYSTIMER_TARGET1)",
    },
    Consumer {
        what: "LEDC",
        site: "ui/display.rs TDeckDisplay::new -> LedcDriver::new",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lowmed_pool_is_eleven_lines_on_core_zero_and_twelve_on_core_one() {
        // Core 0 loses line 4 (reserved on core 0 only), line 22 (EDGE,
        // reserved on core 0) and line 24 to the per-core reserved bits.
        assert_eq!(Core::Core0.lowmed_lines(), 11);
        assert_eq!(Core::Core1.lowmed_lines(), 12);
    }

    #[test]
    fn allocation_prefers_level_one_then_level_two_then_level_three() {
        let plan: Vec<Consumer> = (0..11)
            .map(|_| Consumer {
                what: "filler",
                site: "test",
            })
            .collect();
        let got = simulate(Core::Core0, &plan).unwrap();
        let levels: Vec<u8> = got.iter().map(|a| a.level).collect();
        assert_eq!(levels, [1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 3]);
        let intnos: Vec<u8> = got.iter().map(|a| a.intno).collect();
        assert_eq!(intnos, [2, 3, 9, 12, 13, 17, 18, 19, 20, 21, 23]);
    }

    #[test]
    fn the_regression_is_reproduced_the_prefix_order_fails_at_uart1() {
        // `dba0b45` moved the GPIO arm into `Radio::init`, ahead of UART1.
        // This is the field log, in model form.
        let err = simulate(Core::Core0, HELTEC_V4_CORE0_PRE_FIX)
            .expect_err("the pre-fix order must exhaust the pool");
        assert_eq!(err.what, "UART1");
        assert_eq!(err.free_before, 0);
        assert_eq!(
            err.request, 11,
            "UART1 is the 12th LOWMED request; the GPIO service took the 11th"
        );
    }

    #[test]
    fn the_heltec_fits_with_uart1_and_dio1_both_allocated() {
        let got = simulate(Core::Core0, HELTEC_V4_CORE0).expect("the fixed order must fit");
        assert_eq!(got.len(), 11);
        assert_eq!(Core::Core0.lowmed_lines() - got.len(), 0);
        // UART1 gets the last level-2 line, the DIO1 GPIO service the level-3
        // one — no headroom is left for anything else.
        let uart = got.iter().find(|a| a.what == "UART1").unwrap();
        let gpio = got.iter().find(|a| a.what == "GPIO").unwrap();
        assert_eq!((uart.intno, uart.level), (21, 2));
        assert_eq!((gpio.intno, gpio.level), (23, 3));
    }

    #[test]
    fn lazy_arming_alone_is_not_enough_on_the_heltec_the_ledc_line_must_go() {
        // This is why the buzzer driver stopped calling `LedcDriver::new`:
        // with the LEDC fade ISR still allocated, deferring the GPIO arm only
        // moves the failure from UART1 to the DIO1 interrupt.
        let mut plan = HELTEC_V4_CORE0.to_vec();
        plan.insert(
            9,
            Consumer {
                what: "LEDC",
                site: "ui/heltec_buzzer.rs LedcDriver::new -> ledc_fade_func_install(0)",
            },
        );
        let err = simulate(Core::Core0, &plan).expect_err("must not fit with LEDC");
        assert_eq!(err.what, "GPIO");
        assert_eq!(err.free_before, 0);
    }

    #[test]
    fn the_t_deck_fits_with_zero_headroom_on_core_zero() {
        let got = simulate(Core::Core0, T_DECK_PLUS_CORE0).expect("the T-Deck must fit");
        assert_eq!(got.len(), 11);
        assert_eq!(Core::Core0.lowmed_lines() - got.len(), 0);
        let uart = got.iter().find(|a| a.what == "UART1").unwrap();
        let gpio = got.iter().find(|a| a.what == "GPIO").unwrap();
        assert_eq!((uart.intno, uart.level), (21, 2));
        assert_eq!((gpio.intno, gpio.level), (23, 3));
    }

    #[test]
    fn the_t_deck_has_core_one_headroom_for_the_ui() {
        assert_eq!(free_after(Core::Core1, T_DECK_PLUS_CORE1), 9);
    }

    #[test]
    fn any_additional_core_zero_consumer_now_fails_on_both_boards() {
        // The statement the ADR/doc note makes: both boards are at the limit.
        // A new driver that needs a LOWMED line (another SPI host, an I2C bus,
        // a timer, a second UART) fails on core 0 exactly as UART1 did.
        let extra = Consumer {
            what: "future-driver",
            site: "hypothetical",
        };
        for plan in [HELTEC_V4_CORE0, T_DECK_PLUS_CORE0] {
            let mut extended = plan.to_vec();
            extended.push(extra);
            let err = simulate(Core::Core0, &extended).expect_err("no headroom left");
            assert_eq!(err.what, "future-driver");
            assert_eq!(err.free_before, 0);
        }
    }
}
