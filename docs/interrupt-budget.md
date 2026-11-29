# Interrupt budget: how many CPU interrupt lines are left on each board

**Status:** current as of the buzzer LEDC fade-free duty-write fix and the
arm-once / UART1-ordering fix (branch `fix-buzzer-ledc`, base `heltec-v4` @
`4d23cc5`). Re-measure on hardware with `esp_intr_dump()` if a driver is
added.

This note exists because the budget is **full, not merely tight**, and the
first symptom of exceeding it is a boot that dies in an unrelated driver. It
was written after exactly that happened (see "The regression" below), so treat
it as a hard constraint on new drivers, not as trivia.

The machine-checked version of everything below lives in
`firmware-core/src/interrupt_budget.rs`: the ESP32-S3's interrupt table, both
boards' boot-order ledgers, and tests that fail if a plan stops fitting. Add a
consumer there when you add one here.

## The pool

ESP-IDF hands out CPU interrupt lines from
`components/esp_hw_support/intr_alloc.c`. A driver that passes `0` as its
`esp_intr_alloc` flags — which is what *every* driver in this firmware does —
gets `ESP_INTR_FLAG_LOWMED`, i.e. a **non-shared, level-triggered** line at
priority 1, 2 or 3, allocated on the core that calls `esp_intr_alloc`.

On the ESP32-S3 (`components/esp_hw_support/cpu.c`'s `intr_desc_table`,
ESP-IDF **v5.2.2**, the version this repo pins):

| | core 0 | core 1 |
|---|---|---|
| total CPU interrupt lines | 32 | 32 |
| `LOWMED` non-shared level-triggered lines available | **11** | **12** |
| lines are | intno 2, 3, 9, 12, 13, 17, 18 (level 1), 19–21 (level 2), 23 (level 3) | the same plus intno 4 (level 1) |

The allocator prefers the lowest priority number, then the lowest intno. Once
the pool is empty it logs `No free interrupt inputs for <name> interrupt
(flags 0xE)` and returns `ESP_ERR_NOT_FOUND`; there is no fallback.

Not counted here (they do not use these lines): the interrupt WDT and
cache-error interrupts (routed straight to reserved CPU lines), the NMI/RTC
lines (reserved), and anything that only calls `gpio_isr_handler_add` for a
second pin (it shares the GPIO service's single line).

## Heltec WiFi LoRa 32 V4 (R2 + TFT kit) — core 0: **11/11 used, 0 free**

In boot order. `intno`/level is what the allocator actually assigns, so it
shows *which* line is last.

| # | subsystem | allocation site | intno (level) |
|---|---|---|---|
| 1 | `esp_timer` | IDF `esp_timer_impl_systimer.c:esp_timer_impl_init` | 2 (1) |
| 2 | task WDT | IDF `task_wdt_impl_timergroup.c` (TG0 WDT; `CONFIG_ESP_TASK_WDT_USE_ESP_TIMER` is off) | 3 (1) |
| 3 | brownout | IDF `brownout.c:esp_brownout_init` → `rtc_isr_register` (LP_RTC_TIMER) | 9 (1) |
| 4 | cross-core | IDF `crosscore_int.c:esp_crosscore_int_init` | 12 (1) |
| 5 | FreeRTOS systick | IDF `port_systick.c:vSystimerSetup` (SYSTIMER_TARGET0) | 13 (1) |
| 6 | USB-Serial-JTAG | `main.rs` step 1.5 `usb_serial_jtag_driver_install` | 17 (1) |
| 7 | SPI2 (radio) | `main.rs` step 5a `SpiDriver::new(spi2)` → `spi_master_init_driver` | 18 (1) |
| 8 | I2C0 (CHSC6x touch) | `main.rs` UI block `I2cDriver::new(peripherals.i2c0)` | 19 (2) |
| 9 | SPI3 (LCD) | `main.rs` UI block `SpiDriver::new(spi3)` | 20 (2) |
| 10 | UART1 (GNSS) | `main.rs` step 6 `UartDriver::new(peripherals.uart1)` | 21 (2) |
| 11 | **GPIO (DIO1)** | `radio.rs` `GpioDio1Wait::prepare_to_block`, first blocking wait | 23 (3) |

**Marginal subsystem: the radio's DIO1 GPIO ISR service** — it takes the very
last line. **UART1 is the allocation that dies if anything moves ahead of it.**
Adding any further `LOWMED` consumer on core 0 (a second UART, another I2C or
SPI host, a timer group, a GPIO ISR service installed by different code) will
fail exactly as UART1 did. The next one is not "tight": it is out of lines.

Core 1 on this board has the systick, cross-core and (T-Deck-only) backlight
consumers of the UI task, and plenty of room — but nothing the radio needs can
be moved there without changing which core its ISR runs on.

## T-Deck Plus — core 0: **11/11 used, 0 free**; core 1: 3/12 used

| # | subsystem | allocation site | intno (level) |
|---|---|---|---|
| 1–6 | as above (IDF startup ×5, USB-Serial-JTAG) | | 2, 3, 9, 12, 13, 17 (1) |
| 7 | SPI2 (radio **and** LCD — one host) | `main.rs` step 5a | 18 (1) |
| 8 | I2C1 (GT911 touch + C3 keyboard) | `main.rs` UI block | 19 (2) |
| 9 | I2S0 / GDMA (buzzer) | `ui/mod.rs` `BuzzerDriver::new` → `gdma_register_tx_event_callbacks` | 20 (2) |
| 10 | UART1 (GNSS) | `main.rs` step 6 | 21 (2) |
| 11 | **GPIO (DIO1)** | `radio.rs`, first blocking wait | 23 (3) |

Core 1: cross-core, systick, and the backlight's `LedcDriver` (constructed by
`ui/display.rs`'s `TDeckDisplay::new` **on the UI task**, which is why its LEDC
fade ISR does not appear in the core-0 ledger) — 3 of 12.

So the T-Deck is at the same zero headroom on core 0 as the Heltec. It has
fewer allocations before the radio (no second SPI host) but spends one on the
I2S DMA interrupt instead. **The marginal subsystem on the T-Deck is the DIO1
GPIO ISR service, which takes the last line.**

## The regression this note was written for

`dba0b45` ("arm DIO1 once instead of per wait") fixed a real defect — a
per-`wait_high` `gpio_isr_register`, i.e. a driver call plus potential logging
on the continuous-RX hot path, which deadlocked both cores on the Heltec V4.
But it performed that one arm in `Radio::new`, which moved the **GPIO ISR
service install** from the first DIO1 wait to radio bring-up — *ahead of* the
GNSS UART1 driver install. With 10 of core 0's 11 lines already taken, the
service took the last one and UART1 failed:

```
E (2007) intr_alloc: No free interrupt inputs for UART1 interrupt (flags 0xE)
E (2007) uart: uart_driver_install(1649): Could not allocate an interrupt for UART
E (2017) meshcadet_firmware: fatal error in run(): ESP_ERR_NOT_FOUND
```

Two things follow, and both are in the code now:

1. **The arm is lazy again** — `GpioDio1Wait` arms on the first *blocking*
   wait, exactly once, via the same `ArmOnceState` machine. No per-wait
   registration, and the allocation order is the pre-`dba0b45` one (UART1
   first).
2. **One interrupt consumer was removed** — the Heltec piezo's LEDC channel
   used `esp-idf-hal`'s `LedcDriver`, whose `new` unconditionally calls
   `ledc_fade_func_install(0)`: a `LOWMED` line for a fade engine this firmware
   never uses. `ui/heltec_buzzer.rs` now configures the channel through
   `ledc_timer_config`/`ledc_channel_config` (`LEDC_INTR_DISABLE`) and writes
   duty with the fade-free `ledc_set_duty` + `ledc_update_duty` pair, which is
   what makes the fixed order fit at all: without it, deferring the arm merely
   moves the failure from UART1 to the DIO1 interrupt (pinned by
   `lazy_arming_alone_is_not_enough_on_the_heltec_the_ledc_line_must_go`).
   Note that `ledc_set_duty_and_update` — the thread-safe duty write, and the
   one a straightforward port of `LedcDriver::set_duty` reaches for — is **not**
   fade-free: it validates through `ledc_fade_channel_init_check` and returns
   `ESP_FAIL` with `Fade service not installed` on every call when the service
   is absent. Since the service is deliberately never installed here, the duty
   write must be the plain `ledc_set_duty` + `ledc_update_duty` pair; a
   `ledc_set_duty_and_update` call would fail at runtime without changing the
   line count either way.

Consequence worth stating plainly: on the Heltec the DIO1 interrupt now runs
at **level 3** (intno 23) and the GNSS UART at level 2 — the only lines left.
That is inside `ESP_INTR_FLAG_LOWMED`, i.e. C-callable and FreeRTOS-safe.

## Rule for new drivers

* Before adding a driver that installs an interrupt on **core 0**, add it to
  the board ledger in `firmware-core/src/interrupt_budget.rs` and run
  `cargo test -p firmware-core --locked`. If the plan no longer fits, free a
  line first (remove an unused ISR, move the consumer to core 1, or share an
  existing line) — do not rely on the bench to find it.
* Prefer a driver that **shares an existing line** (the GPIO ISR service, or
  `ESP_INTR_FLAG_SHARED` on a shared source) over one that takes a new line.
* Do not add `LOWMED` allocations to `main::run` before the GNSS UART1 install
  (`main.rs` step 6) unless you have checked this ledger: that is where the
  budget is spent first.
