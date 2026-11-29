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
//! table exists to prevent. [`crate::board_pins::BUZZER_FITTED`] carries that
//! gate (`PanelVariant::TftKit` only).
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

use esp_idf_hal::gpio::OutputPin;
use esp_idf_hal::ledc::{
    config::{Resolution, TimerConfig as LedcTimerConfig},
    LedcChannel, LedcDriver, LedcTimer, LedcTimerDriver, LowSpeed, SpeedMode,
};
use esp_idf_hal::sys::EspError;
use esp_idf_hal::units::FromValueType;
use firmware_core::notification::ToneBurst;
use firmware_core::ui::buzzer::{Output, Player};

/// One buzzer module's PWM sink on the kit's buzzer pin.
///
/// `'d` is the lifetime of the GPIO/LEDC singletons it was built from (the
/// same `'d` `BuzzerDriver` uses on the T-Deck), so the UI runtime can hold
/// either board's sink in one `Option<Buzzer<'d>>`.
pub struct PiezoBuzzer<'d> {
    ledc: LedcDriver<'d>,
    player: Player,
}

impl<'d> PiezoBuzzer<'d> {
    /// PWM resolution. 10 bits is the same choice the T-Deck's backlight
    /// timer makes; at the ESP32-S3's 80 MHz APB clock it caps the timer at
    /// ~78 kHz, far above the ≤ 1 320 Hz the notification policy asks for.
    const RESOLUTION: Resolution = Resolution::Bits10;

    /// Timer frequency configured at construction — the module's own ~4 kHz
    /// resonance, so the very first `play()` can drive a tone without a
    /// reconfigure and the pin always starts from a valid, audible period.
    ///
    /// The duty is 0 from construction onwards: this is the *timer* period,
    /// not an output.
    const IDLE_FREQ_HZ: u32 = 4_000;

    /// Build the sink: configure LEDC timer 0 at [`Self::IDLE_FREQ_HZ`] and
    /// bind channel 0 to `pin` (`Role::Buzzer`, GPIO6 on the R2 TFT kit) at
    /// 0 % duty.
    ///
    /// `channel`/`timer` are the raw LEDC singletons (`ledc.channel0` /
    /// `ledc.timer0`) — see this module's doc for why those two are free on
    /// this board. The timer's period and resolution belong to this sink, so
    /// it configures them itself rather than trusting the call site.
    pub fn new<C, T>(channel: C, timer: T, pin: impl OutputPin + 'd) -> anyhow::Result<Self>
    where
        C: LedcChannel<SpeedMode = LowSpeed> + 'd,
        T: LedcTimer<SpeedMode = LowSpeed> + 'd,
    {
        let timer: LedcTimerDriver<'d, LowSpeed> = LedcTimerDriver::new(
            timer,
            &LedcTimerConfig::new()
                .frequency(Self::IDLE_FREQ_HZ.Hz())
                .resolution(Self::RESOLUTION),
        )
        .map_err(|e| anyhow::anyhow!("buzzer LEDC timer init failed: {:?}", e))?;
        let mut ledc = LedcDriver::new(channel, timer, pin)
            .map_err(|e| anyhow::anyhow!("buzzer LEDC init failed: {:?}", e))?;
        // The channel is configured at duty 0 by `LedcDriver::new`, but state
        // it: "constructed silent" is the invariant every later path keeps.
        ledc.set_duty(0)
            .map_err(|e| anyhow::anyhow!("buzzer LEDC initial silence failed: {:?}", e))?;
        log::info!(
            "buzzer: passive piezo on GPIO{} at {:.1} kHz PWM (LEDC timer0/channel0), idle low",
            crate::board_pins::gpio(firmware_core::board::Role::Buzzer),
            Self::IDLE_FREQ_HZ as f32 / 1_000.0,
        );
        Ok(Self {
            ledc,
            player: Player::new(),
        })
    }

    /// Start `sequence`, replacing anything already playing.
    ///
    /// Returns once the first step is on the pin — the rest of the sequence is
    /// driven by [`Self::poll`].
    pub fn play(&mut self, sequence: &'static [ToneBurst]) {
        let out = self.player.start(sequence, crate::uptime_ms());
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
                let half = self.ledc.get_max_duty() / 2;
                self.set_duty(0)
                    .and_then(|()| self.retune(freq_hz))
                    .and_then(|()| self.set_duty(half))
            }
        };
        if let Err(e) = result {
            // A failed write leaves the pin wherever the last successful call
            // put it, so fail *silent*: the sequence is abandoned rather than
            // retried, and the log names the tone that was dropped.
            log::warn!("buzzer LEDC write failed ({out:?}): {:?}", e);
            self.player.silence();
            let _ = self.set_duty(0);
        }
    }

    fn set_duty(&mut self, duty: u32) -> Result<(), EspError> {
        self.ledc.set_duty(duty)
    }

    /// Retune the channel's LEDC timer to `freq_hz`.
    ///
    /// `LedcDriver` deliberately does not keep its `LedcTimerDriver` alive
    /// (esp-idf-hal takes it by `Borrow` and copies the timer number plus
    /// max duty), so the HAL offers no `set_frequency` on the driver. This is
    /// the same `ledc_set_freq` call `LedcTimerDriver::set_frequency` makes,
    /// on the timer the channel is already bound to.
    fn retune(&mut self, freq_hz: u32) -> Result<(), EspError> {
        // SAFETY: plain IDF driver call, not memory-unsafe; correct because
        // (a) `self.ledc.timer()` is the timer this channel was configured
        // against in `new`, (b) that timer is at `RESOLUTION` bits, which
        // admits every frequency the policy uses, and (c) only the UI task
        // thread (which owns this value) ever calls it.
        unsafe {
            EspError::convert(esp_idf_hal::sys::ledc_set_freq(
                LowSpeed::SPEED_MODE,
                self.ledc.timer(),
                freq_hz,
            ))
        }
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
