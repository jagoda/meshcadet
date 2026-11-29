// SPDX-License-Identifier: GPL-3.0-only
//! Heltec V4 + TFT-kit audible-notification sink: a **passive piezo driven by
//! LEDC PWM**, advanced from the UI tick (non-blocking).
//!
//! # The part, and why this is PWM rather than a level
//!
//! Heltec's own product entry for the kit's buzzer module
//! (<https://heltec.org/project/buzzer>) gives it as: supply 1–25 V, supply
//! current ≤ 5 mA at 3 V, sound pressure level ≥ 65 dB at 10 cm at 3 V,
//! **electrostatic capacitance 12 000 ± 30 % pF at 100 Hz/1 V**, and a
//! ~4 000 Hz oscillation/resonance frequency. Capacitance-plus-wide-supply is
//! the signature of a **bare piezo element**, not of an active buzzer (an
//! active part carries its own oscillator IC, is specified over a narrow DC
//! range, and publishes no element capacitance). Everything below follows from
//! "passive": it needs a *tone*, and a static level produces no sound at all —
//! a piezo is a capacitor, so a held level charges it once and then it sits
//! still.
//!
//! The vendor's own software agrees. Meshtastic's `heltec_v4` target (the
//! R2 + TFT kit — this build's board) defines
//! `-D PIN_BUZZER=6 -D USE_PIN_BUZZER=PIN_BUZZER`
//! (`variants/esp32s3/heltec_v4/platformio.ini`), any board that defines
//! `PIN_BUZZER` gets `external_notification.use_pwm = true` by default
//! (`src/mesh/NodeDB.cpp`, the `#if defined(PIN_BUZZER)` defaults block), and
//! both of its note paths are frequency generators: system tones go through
//! Arduino `tone(pin, Hz, ms)` — an LEDC PWM channel at that frequency — and
//! message ringtones through `rtttl::begin(pin, …)` PWM playback
//! (`src/buzz/buzz.cpp`). Meshtastic drives
//! the same pin Heltec's docs tell kit owners to use —
//! <https://wiki.heltec.org/docs/devices/open-source-hardware/esp32-series/lora-32/wifi-lora-32-expansion-kit/sensor-setting>
//! ("Set the buzzer pin to pin6") — and would get silence or a click out of an
//! active part at those frequencies. MeshCore's `genericBuzzer` additionally
//! parks the same class of pin LOW at rest ("need to pull low by default to
//! avoid extreme power draw"), which is the idle level this driver uses.
//!
//! **The part is therefore driven as a passive piezo: 50 % duty PWM at the
//! tone frequency, 0 % duty (pin low) for silence.** There is no "active
//! level" to get wrong for a piezo — a constant level of either polarity is
//! silent, so a buffered/inverting drive stage (if the module has one) sounds
//! identical and idles identically. The 5 mA-at-3 V element is inside an
//! ESP32-S3 GPIO's drive range either way.
//!
//! # Kit-only, so it is gated on the panel variant
//!
//! The buzzer is an **accessory of the expansion kit**, not a part on the bare
//! V4: it snaps into one of the kit's rear slots and connects over the kit's
//! B2B expansion bus (Heltec's kit guide, above, and the module's "can be
//! directly installed on its expansion board by selecting the B2B interface").
//! On a bare board GPIO6 is just a header pin (the V4 datasheet lists it as
//! `GPIO6, ADC1_CH5, TOUCH6` only), so driving it there would be driving a pin
//! whose load is unknown — exactly the class of thing this project's board
//! table exists to prevent. The line is GPIO6 on the R2/V1 kit tables and
//! GPIO4 on the R8 TFT kit, and [`crate::board_pins::BUZZER_FITTED`] carries
//! the gate: it reads `BoardVariant::buzzer_fitted()` and is true only for a
//! `PanelVariant::TftKit` build, so a bare-panel board never drives a buzzer
//! pin whose load is unknown.
//!
//! # Why LEDC timer 0 / channel 0 are free on this board
//!
//! The T-Deck needs LEDC timer 1 / channel 1 for its backlight boost converter.
//! The Heltec kit's backlight is a **digital** GPIO (`PanelBacklightMode::
//! Digital` in `firmware-core::board`, pinned by a `const _: () = assert!` in
//! `ui/display.rs`): `HeltecDisplay::new` takes the backlight LEDC channel and
//! timer only to keep one constructor shape across boards and **drops both
//! unused**, driving the pin as a plain output. No LEDC channel on this board
//! is therefore bound to timer 1 (whose 2 kHz config is written by
//! `ui_task`'s backlight timer construction and then reset on drop). This sink
//! takes **timer 0 / channel 0**, which nothing else in this build touches.
//!
//! # Pitch: the shared policy's frequencies are for the T-Deck's speaker
//!
//! The notification policy's tones (220–1 320 Hz) were chosen for the
//! T-Deck Plus's broadband I2S speaker and are exactly what that sink keeps
//! playing. **Pitch is a property of the transducer, not of the pattern**, and
//! this sink's transducer is a ~4 kHz resonator: driving it at 784 Hz (the
//! admin-menu `PinSuccess` confirmation) is far off resonance and effectively
//! inaudible — the hardware-observed silence this sink fixes.
//!
//! So this sink renders every `ToneBurst`'s pitch through
//! [`firmware_core::ui::piezo::piezo_freq_hz`], a host-tested linear map from
//! the policy's 220–1 320 Hz range onto 3 700–4 300 Hz (±7.5 % around the
//! module's nominal 4 kHz resonance). The map preserves order and relative
//! spacing, so the two-tone chirps still sound low-then-high; `freq_hz == 0`
//! stays silent. The *pattern* — tones, order, durations, gaps — is untouched
//! and still comes from [`firmware_core::ui::buzzer`]. The T-Deck's I2S path
//! never sees this map.
//!
//! # Non-blocking, and how a tone is guaranteed to end
//!
//! `play()` only *starts* a sequence: it applies the first step and returns.
//! [`PiezoBuzzer::poll`] — called once per `UiRuntime::step()`, i.e. every
//! 16 ms awake / 50 ms asleep — advances the shared
//! [`firmware_core::ui::buzzer::Player`] state machine, which owns the
//! deadlines and guarantees the terminal state is silence. The UI task is
//! never stalled for a tone (the T-Deck's I2S sink blocks for up to ~1 s; this
//! one blocks for at most the two LEDC register writes of one step change).
//!
//! Tone *boundaries* are therefore quantised to the UI tick (a 60 ms tone can
//! last up to one tick longer while the screen is asleep); the total sequence
//! duration is exact, and a late poll silences rather than stretches. Every
//! exit path drops the duty to zero: the terminal `Player` step, an explicit
//! `silence()`, and this type's `Drop` — a tone that was started is never
//! left energised by an early return or a panic unwinding through the UI task.
//! A *failed* LEDC write parks the channel harder than that (output disabled,
//! idle level LOW) before the error is returned, and the same parking runs on
//! the drop of a sink whose construction failed — the pin is idle low on every
//! path, not just the graceful ones.

use core::marker::PhantomData;

use esp_idf_hal::gpio::OutputPin;
use esp_idf_hal::ledc::{
    config::{Resolution, TimerConfig as LedcTimerConfig},
    LedcChannel, LedcTimer, LedcTimerDriver, LowSpeed, SpeedMode,
};
use esp_idf_hal::sys::{
    ledc_channel_config, ledc_channel_config_t, ledc_channel_t, ledc_intr_type_t_LEDC_INTR_DISABLE,
    ledc_set_duty, ledc_set_freq, ledc_stop, ledc_timer_t, ledc_update_duty, EspError,
};
use esp_idf_hal::units::FromValueType;
use firmware_core::notification::ToneBurst;
use firmware_core::ui::buzzer::{total_duration_ms, Output, Player};
use firmware_core::ui::piezo;

/// The module's nominal resonance frequency, from Heltec's product entry
/// (~4 000 Hz). Both the idle timer period and the diagnostics self-test
/// burst use it; orthogonally, the policy map's band is centred on it.
const PIEZO_RESONANCE_HZ: u32 = 4_000;

/// One buzzer module's PWM sink on the kit's buzzer pin.
///
/// `'d` is the lifetime of the GPIO/LEDC singletons it was built from (the
/// same `'d` `BuzzerDriver` uses on the T-Deck), so the UI runtime can hold
/// either board's sink in one `Option<Buzzer<'d>>`.
pub struct PiezoBuzzer<'d> {
    pwm: PiezoPwm<'d>,
    player: Player,
    /// Which pitch space the player's current sequence is expressed in.
    pitch: Pitch,
}

/// Which pitch space [`PiezoBuzzer::apply`] should interpret a tone in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pitch {
    /// Shared notification-policy frequencies — map into the piezo band.
    Policy,
    /// Already in the piezo band (the diagnostics boot burst) — drive as-is.
    /// Gated with its only producer so a production build has no dead variant.
    #[cfg(feature = "diagnostics")]
    Band,
}

/// The channel's PWM, configured through the raw LEDC driver calls rather
/// than `esp-idf-hal`'s `LedcDriver`.
///
/// # Why not `LedcDriver` — one CPU interrupt line
///
/// `LedcDriver::new` calls `ledc_fade_func_install(0)` unconditionally
/// (`esp-idf-hal-0.46.2/src/ledc.rs`: *"It looks like ledc_channel_config
/// requires the fade function to be installed. I don't see why it is necessary
/// yet"*). That install is a non-shared, level-triggered `esp_intr_alloc` at
/// levels 1–3 — one of the eleven lines the ESP32-S3's core 0 has for driver
/// interrupts — and this sink never fades: it only ever writes a duty
/// directly. On the Heltec V4 the line it took was the last one before
/// the GNSS UART1 driver install, which is exactly the boot failure this
/// module's fix removes: `firmware_core::interrupt_budget`'s
/// `HELTEC_V4_CORE0_PRE_FIX` ledger reproduces it and
/// `lazy_arming_alone_is_not_enough_on_the_heltec_the_ledc_line_must_go`
/// pins that the DIO1 interrupt cannot be allocated while this line is held.
///
/// Dropping `LedcDriver` in favour of the raw calls below is therefore not a
/// style preference — it is what leaves room for **both** UART1 and the
/// radio's DIO1 interrupt on this board.
///
/// # The fade service is not merely unused here — it is never installed
///
/// Because `ledc_fade_func_install` is what the interrupt line buys, this
/// module deliberately never installs it. That makes the whole fade-service
/// API surface unusable, including the one call that *looks* like a plain
/// duty write: `ledc_set_duty_and_update` validates its target through
/// `ledc_fade_channel_init_check`, which fails with
/// `ledc: Fade service not installed, call ledc_fade_func_install` and
/// `ESP_FAIL` on every call when the service is absent (ESP-IDF v5.2.2
/// `components/driver/ledc/ledc.c`). Using it here — as this module first
/// did, copying `LedcDriver::set_duty` — made `PiezoBuzzer::new` fail its
/// initial-silence write and the whole sink stay unconstructed, i.e. a
/// silent buzzer on a board with zero spare interrupt lines.
///
/// So the duty write is the plain, fade-free pair:
/// `ledc_set_duty` (stage the duty, leaving hpoint unchanged at the 0
/// `ledc_channel_config` wrote) followed by `ledc_update_duty` (latch it).
/// Neither consults the fade service. The pair is documented as *not*
/// thread-safe by IDF, and is used here only because this channel is owned
/// exclusively by this struct, which the UI task alone drives: no second
/// task and no ISR touches it (`LEDC_INTR_DISABLE`). The thread-safe variant
/// is `ledc_set_duty_and_update`, and it is exactly the one that needs the
/// fade service this build cannot afford.
///
/// Everything else `LedcDriver` did is reproduced 1:1: a `ledc_timer_config`
/// via `LedcTimerDriver`, then `ledc_channel_config` with `LEDC_INTR_DISABLE`,
/// duty 0, hpoint 0.
struct PiezoPwm<'d> {
    channel: ledc_channel_t,
    timer: ledc_timer_t,
    /// Kept alive because it owns the timer's configuration for the same
    /// lifetime `LedcDriver` borrowed it for; dropping it resets the timer
    /// counter (`ledc_timer_rst`), which is the HAL's own `Drop` behaviour.
    _timer: LedcTimerDriver<'d, LowSpeed>,
    _p: PhantomData<&'d ()>,
}

impl<'d> PiezoPwm<'d> {
    /// `(1 << duty_resolution) - 1` for [`PiezoBuzzer::RESOLUTION`]
    /// (`Bits10`). `LedcDriver::get_max_duty` would have computed the same
    /// number from the timer's resolution.
    const MAX_DUTY: u32 = (1 << 10) - 1;

    /// Configure the timer and bind the channel to `pin` at 0 % duty, with
    /// the fade interrupt explicitly disabled. See the type doc for why this
    /// is not `LedcDriver::new`.
    fn new<C, T>(_channel: C, timer: T, pin: impl OutputPin + 'd) -> Result<Self, EspError>
    where
        // `C` is a zero-sized peripheral token: it selects the channel by type
        // (`C::channel()`), exactly as `LedcDriver::new` treats it.
        C: LedcChannel<SpeedMode = LowSpeed> + 'd,
        T: LedcTimer<SpeedMode = LowSpeed> + 'd,
    {
        let timer_driver: LedcTimerDriver<'d, LowSpeed> = LedcTimerDriver::new(
            timer,
            &LedcTimerConfig::new()
                .frequency(PiezoBuzzer::IDLE_FREQ_HZ.Hz())
                .resolution(PiezoBuzzer::RESOLUTION),
        )?;
        let channel_num: ledc_channel_t = C::channel() as _;
        let timer_num: ledc_timer_t = T::timer() as _;
        let channel_config = ledc_channel_config_t {
            gpio_num: pin.pin() as _,
            speed_mode: LowSpeed::SPEED_MODE,
            channel: channel_num,
            intr_type: ledc_intr_type_t_LEDC_INTR_DISABLE,
            timer_sel: timer_num,
            duty: 0,
            hpoint: 0,
            ..Default::default()
        };
        // SAFETY: plain IDF driver call, not memory-unsafe; correct because
        // the timer was just configured by `LedcTimerDriver::new`, the pin is
        // lent by the caller for `'d`, and `channel`/`timer` are this build's
        // dedicated singletons (see the module doc).
        unsafe { EspError::convert(ledc_channel_config(&channel_config))? };
        Ok(Self {
            channel: channel_num,
            timer: timer_num,
            _timer: timer_driver,
            _p: PhantomData,
        })
    }

    /// Duty write, clamped to the configured resolution: the plain
    /// `ledc_set_duty` + `ledc_update_duty` pair, in place of
    /// `LedcDriver::set_duty`'s fade-service
    /// `ledc_set_duty_and_update` (see the type doc for why that call is
    /// unusable on this board).
    ///
    /// A failure parks the channel at its idle (LOW) level before returning,
    /// so no caller can leave a half-applied write driving the pin: the two
    /// calls are separate, and a write that stages a duty and then fails to
    /// latch it must not be left to whatever the register happens to hold.
    fn set_duty(&mut self, duty: u32) -> Result<(), EspError> {
        // SAFETY: plain IDF driver calls on this struct's own channel, which
        // `new` configured; single-task use only (see the type doc), so the
        // non-thread-safe pair is what this channel needs.
        let result = unsafe {
            EspError::convert(ledc_set_duty(
                LowSpeed::SPEED_MODE,
                self.channel,
                duty.min(Self::MAX_DUTY),
            ))
            .and_then(|()| {
                EspError::convert(ledc_update_duty(LowSpeed::SPEED_MODE, self.channel))
            })
        };
        if result.is_err() {
            self.park_idle_low();
        }
        result
    }

    /// Disable the channel's output and drive the pin to its idle (LOW) level
    /// — what `LedcDriver::drop` does, and the terminal state of every failure
    /// path in this module.
    ///
    /// Idempotent, and safe to call on a channel whose duty writes are
    /// failing: it is the driver call that needs no staged duty, so it is the
    /// one that can still put the pin in a known state (idle low, output
    /// disabled) when `ledc_set_duty`/`ledc_update_duty` cannot. A later
    /// `set_duty` re-enables the output via `ledc_update_duty`, so parking is
    /// not a one-way state.
    fn park_idle_low(&mut self) {
        // SAFETY: plain IDF driver call on this struct's own channel.
        let _ = unsafe { EspError::convert(ledc_stop(LowSpeed::SPEED_MODE, self.channel, 0)) };
    }

    /// Retune the channel's timer.
    fn set_frequency(&mut self, freq_hz: u32) -> Result<(), EspError> {
        // SAFETY: plain IDF driver call on this struct's own timer.
        unsafe { EspError::convert(ledc_set_freq(LowSpeed::SPEED_MODE, self.timer, freq_hz)) }
    }
}

impl Drop for PiezoPwm<'_> {
    /// What `LedcDriver::drop` does: disable the channel's output and drive
    /// the pin to its idle (LOW) level. `PiezoBuzzer::drop` has already taken
    /// the duty to zero, so the unenergised invariant holds on every path —
    /// including a `PiezoBuzzer::new` that fails after the channel was bound,
    /// where this runs on the way out and leaves the pin idle low.
    fn drop(&mut self) {
        self.park_idle_low();
    }
}

impl<'d> PiezoBuzzer<'d> {
    /// PWM resolution. 10 bits is the same choice the T-Deck's backlight
    /// timer makes; at the ESP32-S3's 80 MHz APB clock it caps the timer at
    /// ~78 kHz, far above the ≤ 4 300 Hz every pitched tone this sink drives
    /// asks for (`firmware_core::ui::piezo::BAND_MAX_HZ`).
    const RESOLUTION: Resolution = Resolution::Bits10;

    /// Timer frequency configured at construction — the module's own ~4 kHz
    /// resonance, so the very first `play()` can drive a tone without a
    /// reconfigure and the pin always starts from a valid, audible period.
    ///
    /// The duty is 0 from construction onwards: this is the *timer* period,
    /// not an output.
    const IDLE_FREQ_HZ: u32 = PIEZO_RESONANCE_HZ;

    /// Build the sink: configure LEDC timer 0 at [`Self::IDLE_FREQ_HZ`] and
    /// bind channel 0 to `pin` (`Role::Buzzer`, GPIO6 on the R2 TFT kit) at
    /// 0 % duty.
    ///
    /// `channel`/`timer` are the raw LEDC singletons (`ledc.channel0` /
    /// `ledc.timer0`) — see this module's doc for why those two are free on
    /// this board. The timer's period and resolution belong to this sink, so
    /// it configures them itself rather than trusting the call site.
    ///
    /// # All-or-nothing, and silent on every failure path
    ///
    /// There is no partially-initialised sink: the timer is configured first
    /// (nothing is bound to the pin yet, so a failure there leaves the pin
    /// untouched), then the channel is bound *and* proven at 0 % duty inside
    /// this call. If either the bind or the initial-silence write fails, the
    /// `Err` return drops the half-built `PiezoPwm`, whose `Drop` parks the
    /// channel — output disabled, idle level 0 — and `PiezoPwm::set_duty`
    /// parks it directly on a failed write too. So the pin ends **idle low**
    /// on every failure path, never driven at whatever duty register a failed
    /// sequence left behind. The caller (`UiRuntime::new`) logs the returned
    /// error and runs the UI visual-only; nothing retries and nothing sounds.
    pub fn new<C, T>(channel: C, timer: T, pin: impl OutputPin + 'd) -> anyhow::Result<Self>
    where
        C: LedcChannel<SpeedMode = LowSpeed> + 'd,
        T: LedcTimer<SpeedMode = LowSpeed> + 'd,
    {
        let mut pwm = PiezoPwm::new(channel, timer, pin)
            .map_err(|e| anyhow::anyhow!("buzzer LEDC init failed: {:?}", e))?;
        // The channel is configured at duty 0 by `PiezoPwm::new`, but state
        // it: "constructed silent" is the invariant every later path keeps.
        // A failure here parks the channel in `set_duty` itself, so the
        // `?` cannot return a sink whose pin is driving.
        pwm.set_duty(0)
            .map_err(|e| anyhow::anyhow!("buzzer LEDC initial silence failed: {:?}", e))?;
        log::info!(
            "buzzer: passive piezo on GPIO{} at {:.1} kHz PWM (LEDC timer0/channel0), idle low",
            crate::board_pins::gpio(firmware_core::board::Role::Buzzer),
            Self::IDLE_FREQ_HZ as f32 / 1_000.0,
        );
        Ok(Self {
            pwm,
            player: Player::new(),
            pitch: Pitch::Policy,
        })
    }

    /// Start `sequence`, replacing anything already playing.
    ///
    /// Returns once the first step is on the pin — the rest of the sequence is
    /// driven by [`Self::poll`].
    pub fn play(&mut self, sequence: &'static [ToneBurst]) {
        self.pitch = Pitch::Policy;
        let out = self.player.start(sequence, crate::uptime_ms());
        // Once per sequence, never per tick: a notification is a rare event,
        // but this runs on the UI task's stdio path, so it carries the same
        // "no hot-path logging" discipline as the interrupt budget. Event
        // names are not available at this layer (the dispatcher slot has
        // already been consumed), so report the facts that identify the
        // sequence: its first *rendered* pitch, its burst count, and its
        // total planned duration.
        if let Some(first) = sequence.first() {
            log::info!(
                "buzzer: piezo sequence — {} burst(s), {} ms total, first tone {} Hz (policy {} Hz; band {}–{} Hz)",
                sequence.len(),
                total_duration_ms(sequence),
                piezo::piezo_freq_hz(first.freq_hz),
                first.freq_hz,
                piezo::BAND_MIN_HZ,
                piezo::BAND_MAX_HZ,
            );
        }
        self.apply(out);
    }

    /// Play one short in-band burst for the `diagnostics` build's boot
    /// self-test.
    ///
    /// This is deliberately **not** a notification: no dispatcher event, no
    /// policy sequence, no `tone_sequence` table entry. It starts one 150 ms
    /// burst at the element's nominal resonance ([`PIEZO_RESONANCE_HZ`]) in
    /// [`Pitch::Band`], i.e. without the policy-to-band map, and is armed
    /// exactly once per boot by `UiRuntime::step()` (the caller) so a bench
    /// observer can confirm the transducer is fitted and driven before
    /// testing the notification path. Playback still ends through the same
    /// [`Player`] terminal-silence contract as every other tone.
    ///
    /// Built with `--features board-heltec-v4,diagnostics` (the repository
    /// README's Heltec diagnostics build section gives the exact command), so
    /// "is my optional buzzer module fitted and working?" is answered by one
    /// beep at boot rather than by listening for a notification.
    #[cfg(feature = "diagnostics")]
    pub fn play_diagnostic_burst(&mut self) {
        static BURST: [ToneBurst; 1] = [ToneBurst {
            freq_hz: PIEZO_RESONANCE_HZ,
            dur_ms: 150,
        }];
        self.pitch = Pitch::Band;
        let out = self.player.start(&BURST, crate::uptime_ms());
        log::info!(
            "buzzer: diagnostics boot burst — {} Hz for {} ms (transducer self-test)",
            BURST[0].freq_hz,
            BURST[0].dur_ms,
        );
        self.apply(out);
    }

    /// Advance the sequence to `now_ms` (`crate::uptime_ms()`). Cheap and
    /// silent when nothing is playing (`Player::poll` returns `None`).
    pub fn poll(&mut self, now_ms: u64) {
        if let Some(out) = self.player.poll(now_ms) {
            self.apply(out);
        }
    }

    /// Stop immediately and drop the duty to zero.
    pub fn silence(&mut self) {
        let out = self.player.silence();
        self.apply(out);
    }

    /// Apply one [`Output`] to the LEDC channel.
    ///
    /// A retune always passes through 0 % duty first: changing the timer period
    /// while the channel is driving would emit a half-cycle of the old/new
    /// period as a click. (In practice every step change lands in the policy's
    /// 30 ms gap, but the ordering makes that a property of this function
    /// rather than of the table.)
    fn apply(&mut self, out: Output) {
        let result = match out {
            Output::Silence => self.set_duty(0),
            Output::Tone { freq_hz } => {
                let hz = match self.pitch {
                    Pitch::Policy => piezo::piezo_freq_hz(freq_hz),
                    #[cfg(feature = "diagnostics")]
                    Pitch::Band => freq_hz,
                };
                // `Player` reports gaps as `Output::Silence`, never as a
                // zero-frequency tone, but zero must still mean silence here:
                // `ledc_set_freq(0)` is not a valid retune.
                if hz == 0 {
                    self.set_duty(0)
                } else {
                    let half = PiezoPwm::MAX_DUTY / 2;
                    self.set_duty(0)
                        .and_then(|()| self.retune(hz))
                        .and_then(|()| self.set_duty(half))
                }
            }
        };
        if let Err(e) = result {
            // The failed write has already parked the channel at its idle
            // (LOW) level with its output disabled (see `PiezoPwm::set_duty`),
            // so fail *silent*: the sequence is abandoned rather than retried,
            // and the log names the tone that was dropped.
            log::warn!("buzzer LEDC write failed ({out:?}): {:?}", e);
            self.player.silence();
        }
    }

    fn set_duty(&mut self, duty: u32) -> Result<(), EspError> {
        self.pwm.set_duty(duty)
    }

    /// Retune the channel's LEDC timer to `freq_hz`, which [`Self::apply`]
    /// has already mapped into the piezo band when appropriate.
    ///
    /// A retune always passes through 0 % duty first (see [`Self::apply`]);
    /// the timer stays at [`Self::RESOLUTION`] bits, whose period range admits
    /// every mapped frequency (≤ 4 300 Hz).
    fn retune(&mut self, freq_hz: u32) -> Result<(), EspError> {
        self.pwm.set_frequency(freq_hz)
    }
}

impl Drop for PiezoBuzzer<'_> {
    /// Never leave the buzzer energised: whatever state the sequence was in,
    /// the channel's duty goes to zero here.
    ///
    /// This is the guard, not a careful sequence of call sites: a panic
    /// unwinding through the UI task, an early `return`, or the UI runtime
    /// being rebuilt all land here, and `silence()` is the same 0 %-duty write
    /// the normal terminal step performs.
    fn drop(&mut self) {
        self.silence();
    }
}
