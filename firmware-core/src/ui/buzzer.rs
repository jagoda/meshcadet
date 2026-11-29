// SPDX-License-Identifier: GPL-3.0-only
//! Audible-notification **policy** (what a notification sounds like) plus the
//! I2S square-wave sample generator that one of the two sinks uses.
//!
//! # Why the policy lives here
//!
//! The firmware has two audio sinks, and they share nothing at the hardware
//! level:
//!
//! | board | sink | how |
//! |---|---|---|
//! | T-Deck Plus | I2S0 → onboard speaker | software-synthesized 16-bit PCM streamed by `firmware/src/ui/mod.rs`'s `BuzzerDriver` (blocking for one sequence, ≤ ~1 s) |
//! | Heltec V4 + TFT kit | GPIO6 → the kit's piezo | LEDC PWM at the tone frequency, advanced from the UI tick by `firmware/src/ui/heltec_buzzer.rs` (non-blocking) |
//!
//! What they must agree on is the *pattern*: which tones, in which order, for
//! how long, and how much silence between them. That is board-independent
//! data, and it is the part worth testing on the host — this crate is the
//! host-testable half of the detached, cross-compiled `firmware` crate
//! (`cargo test` in `firmware/` type-checks only; see
//! `docs/adr/0005-firmware-core-extraction.md`), so a `#[cfg(test)]` there
//! would never run.
//!
//! [`audible_steps`] is the single definition of that pattern, in the exact
//! shape the T-Deck's I2S sink has always emitted it: **each tone burst
//! followed by [`GAP_MS`] of silence, including a trailing gap after the last
//! burst**. `firmware::ui::BuzzerDriver::play` iterates it directly, so the
//! I2S path cannot drift from the table this module's tests pin, and
//! [`Player`] — the sequencer the Heltec sink drives — walks the same steps.
//!
//! The per-event table itself (`notification::tone_sequence`) stays in
//! [`crate::notification`], next to `NotifEvent`/`NotifPrefs`; this module owns
//! the gap, the flattened step list, and the sequencing rules on top of it.
//!
//! # `Player`: the "always ends" contract
//!
//! [`Player`] is a pure state machine: `start` at a timestamp, then `poll` at
//! whatever cadence the caller happens to have. For **any** tone sequence and
//! **any** monotonic clock it guarantees:
//!
//! - the terminal state is always silence and [`Player::is_active`] is
//!   `false`; the total wall-clock duration is exactly
//!   [`total_duration_ms`];
//! - a *late* poll silences rather than extends: step deadlines are absolute
//!   (cumulative from the start), so a stalled caller skips tone windows
//!   instead of stretching them and never keeps a tone energised past the
//!   sequence's scheduled end;
//! - `start` while a sequence is playing replaces it outright, so a second
//!   notification can never inherit the first one's remaining tones.
//!
//! What a pure state machine cannot do is act while nobody polls. The Heltec
//! sink therefore also has a `Drop` that forces the PWM duty to zero, and
//! `UiRuntime::step()` — where the poll lives — runs every 16 ms awake /
//! 50 ms asleep ([`crate::ui::idle_tick`]). A tone's *boundaries* are
//! quantised to that tick (a 60 ms tone can last up to one tick longer while
//! the screen is asleep); the sequence's total duration is not.

use crate::notification::ToneBurst;

/// Silence inserted between consecutive tone bursts of one notification, in
/// milliseconds — part of the audible pattern, not of any one sink.
///
/// This is the value the T-Deck's I2S sink has streamed since the buzzer
/// landed (`BuzzerDriver::GAP_MS` before this module owned the policy); it
/// moved here so both sinks play the same gaps and a host test can pin it.
pub const GAP_MS: u32 = 30;

/// The tone sequence rendered as flat, sink-consumable steps.
///
/// Yields each burst of `sequence` followed by [`GAP_MS`] of silence — the
/// trailing gap after the final burst included, because that is what the I2S
/// sink has always emitted and it is what lets the speaker settle before the
/// next notification. `freq_hz == 0` marks a silence step, the sentinel
/// [`square_wave_sample`] already uses.
///
/// ```text
/// [880/120, 1320/80]  ->  880/120, 0/30, 1320/80, 0/30
/// ```
pub fn audible_steps(sequence: &[ToneBurst]) -> impl Iterator<Item = ToneBurst> + '_ {
    sequence.iter().flat_map(|burst| {
        [
            *burst,
            ToneBurst {
                freq_hz: 0,
                dur_ms: GAP_MS,
            },
        ]
    })
}

/// Total wall-clock duration of `sequence`, gaps included: the sum of the
/// burst durations plus one [`GAP_MS`] per burst.
pub fn total_duration_ms(sequence: &[ToneBurst]) -> u32 {
    sequence.iter().map(|burst| burst.dur_ms + GAP_MS).sum()
}

/// One hardware action for a non-blocking sink: drive a tone, or be silent.
///
/// Deliberately duration-free — a sink only needs to know what to put on the
/// pin right now; *when* to change it is [`Player`]'s business.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Drive a square wave (50 % PWM) at `freq_hz`.
    Tone { freq_hz: u32 },
    /// Zero output: no tone, pin idle.
    Silence,
}

/// Non-blocking playback state machine over [`audible_steps`].
///
/// See this module's "always ends" section for the full contract. Intended
/// use:
///
/// ```rust,ignore
/// apply(player.start(sequence, now_ms));
/// // …on every UI tick:
/// if let Some(out) = player.poll(now_ms) { apply(out); }
/// ```
///
/// `start` is the only way in and `poll` the only way forward; both are total,
/// so no sequence shape (empty, one burst, several bursts) and no poll timing
/// can leave the machine active forever or return a tone after the sequence's
/// scheduled end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Player {
    /// The sequence being played; empty when idle.
    sequence: &'static [ToneBurst],
    /// Index into the flattened step list: even = burst `step / 2`, odd = the
    /// gap that follows it.
    step: usize,
    /// Absolute end of the current step on the caller's `now_ms` clock.
    deadline_ms: u64,
    /// Absolute end of the whole sequence on the caller's `now_ms` clock.
    ends_at_ms: u64,
    /// `true` from `start` until the terminal silence has been emitted.
    active: bool,
}

impl Player {
    /// A player with nothing to play (silent, inactive).
    pub const fn new() -> Self {
        Self {
            sequence: &[],
            step: 0,
            deadline_ms: 0,
            ends_at_ms: 0,
            active: false,
        }
    }

    /// Begin `sequence` at `now_ms` — replacing anything already playing — and
    /// return the [`Output`] to apply immediately.
    ///
    /// An empty sequence is silence and leaves the player inactive: `start`
    /// never hands out a tone it cannot also end.
    pub fn start(&mut self, sequence: &'static [ToneBurst], now_ms: u64) -> Output {
        *self = Self::new();
        let Some(first) = sequence.first() else {
            return Output::Silence;
        };
        self.sequence = sequence;
        self.step = 0;
        self.deadline_ms = now_ms.saturating_add(first.dur_ms as u64);
        self.ends_at_ms = now_ms.saturating_add(total_duration_ms(sequence) as u64);
        self.active = true;
        self.current_output()
    }

    /// Advance to whatever step `now_ms` falls in, returning the [`Output`] to
    /// apply — or `None` when the hardware state is unchanged (nothing to do
    /// this tick).
    ///
    /// Step deadlines are cumulative from `start`, so a poll that arrives late
    /// *skips* the steps whose windows have already passed rather than
    /// replaying or stretching them. Once the last step's window has passed
    /// the player goes inactive and this returns one final [`Output::Silence`]
    /// — unconditionally, whether or not that poll also crossed a tone, so the
    /// terminal transition always leaves the caller silent.
    pub fn poll(&mut self, now_ms: u64) -> Option<Output> {
        if !self.active {
            return None;
        }
        let mut advanced = false;
        while self.active && now_ms >= self.deadline_ms {
            self.step += 1;
            advanced = true;
            if self.step >= self.sequence.len() * 2 {
                self.active = false;
                break;
            }
            self.deadline_ms = self
                .deadline_ms
                .saturating_add(self.step_duration_ms() as u64);
        }
        if !advanced {
            return None;
        }
        if !self.active {
            // Unconditionally — not "only if the last step was a tone": a
            // single late poll can jump across a tone AND its gap in one call,
            // so the step that just ended says nothing about what the sink is
            // currently driving. One idempotent silence write is the price of
            // the guarantee that the terminal transition always leaves the
            // caller silent.
            return Some(Output::Silence);
        }
        Some(self.current_output())
    }

    /// Stop immediately, returning [`Output::Silence`] for the caller to apply.
    pub fn silence(&mut self) -> Output {
        *self = Self::new();
        Output::Silence
    }

    /// `true` while a sequence is playing (i.e. until the terminal silence).
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Absolute instant the current sequence is scheduled to end, on the same
    /// clock `start` was given — `None` when idle.
    pub const fn ends_at_ms(&self) -> Option<u64> {
        if self.active {
            Some(self.ends_at_ms)
        } else {
            None
        }
    }

    fn step_duration_ms(&self) -> u32 {
        if self.step.is_multiple_of(2) {
            self.sequence[self.step / 2].dur_ms
        } else {
            GAP_MS
        }
    }

    fn current_output(&self) -> Output {
        self.output_at(self.step)
    }

    /// What step `step` drives, for `step < sequence.len() * 2`.
    fn output_at(&self, step: usize) -> Output {
        debug_assert!(step < self.sequence.len() * 2);
        if step.is_multiple_of(2) {
            let burst = self.sequence[step / 2];
            if burst.freq_hz == 0 {
                Output::Silence
            } else {
                Output::Tone {
                    freq_hz: burst.freq_hz,
                }
            }
        } else {
            Output::Silence
        }
    }
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

/// Pure square-wave sample generator for `sample_index` of a `freq_hz` tone
/// at `sample_rate_hz`, returning `+amplitude`/`-amplitude` (or `0` for
/// `freq_hz == 0`, used for the silence gap between bursts).
///
/// Extracted as a standalone function (no I2S/hardware dependency) so the
/// part of `BuzzerDriver` most likely to carry a subtle bug — the duty-cycle
/// arithmetic — has a host-checkable unit test independent of the
/// esp-idf-hal I2S stack.
///
/// `.max(1)` guards the `sample_rate_hz / freq_hz` division against a
/// `freq_hz == 0` (silence) caller; `.max(2)` guards the `% samples_per_cycle`
/// below against a division/modulo by zero if `freq_hz` ever exceeded the
/// Nyquist limit (`sample_rate_hz`) — not reachable from the current
/// `notification::tone_sequence()` table (max 1320 Hz vs. an 8 kHz sample
/// rate), but cheap to make unconditionally safe.
pub fn square_wave_sample(
    sample_index: u32,
    freq_hz: u32,
    sample_rate_hz: u32,
    amplitude: i16,
) -> i16 {
    if freq_hz == 0 {
        return 0;
    }
    let samples_per_cycle = (sample_rate_hz / freq_hz.max(1)).max(2);
    if (sample_index % samples_per_cycle) < samples_per_cycle / 2 {
        amplitude
    } else {
        -amplitude
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::{
        tone_sequence, NotifDispatcher, NotifEvent, NotifPrefs, ALL_NOTIF_EVENTS,
    };

    /// The `(freq_hz, dur_ms)` stream the T-Deck's I2S sink emitted before the
    /// policy was extracted: `tone_sequence()` in event order, with the sink's
    /// `GAP_MS = 30` after every burst — the trailing one included, exactly as
    /// its `play()` loop has always appended it.
    ///
    /// This table IS the T-Deck's audible behaviour. `BuzzerDriver::play`
    /// iterates [`audible_steps`], so pinning these literals here pins what
    /// the speaker is fed; the sample generator itself is unchanged and has
    /// its own tests at the bottom of this module.
    const HISTORIC_I2S_STREAM: &[(NotifEvent, &[(u32, u32)])] = &[
        (
            NotifEvent::IncomingDm,
            &[(880, 120), (0, 30), (1320, 80), (0, 30)],
        ),
        (
            NotifEvent::IncomingGroupMsg,
            &[(660, 100), (0, 30), (880, 100), (0, 30)],
        ),
        (NotifEvent::DmAcked, &[(1047, 60), (0, 30)]),
        (NotifEvent::ChannelAcked, &[(1047, 60), (0, 30)]),
        (
            NotifEvent::Provisioned,
            &[
                (523, 150),
                (0, 30),
                (784, 150),
                (0, 30),
                (1047, 250),
                (0, 30),
            ],
        ),
        (NotifEvent::TelemetryResponse, &[(880, 80), (0, 30)]),
        (
            NotifEvent::PinError,
            &[(330, 200), (0, 30), (220, 300), (0, 30)],
        ),
        (
            NotifEvent::PinSuccess,
            &[(784, 100), (0, 30), (1047, 150), (0, 30)],
        ),
    ];

    /// Tick periods the UI loop actually uses (16 ms awake, 50 ms asleep —
    /// [`crate::ui::idle_tick`]) plus deliberately hostile ones on both sides:
    /// 1 ms, a period longer than one burst, and one longer than a whole
    /// sequence.
    const TICK_PERIODS_MS: &[u64] = &[1, 2, 5, 16, 17, 50, 75, 250, 1_000, 10_000];

    fn steps(event: NotifEvent) -> Vec<(u32, u32)> {
        audible_steps(tone_sequence(event))
            .map(|step| (step.freq_hz, step.dur_ms))
            .collect()
    }

    fn tone_ms(sequence: &[ToneBurst]) -> u64 {
        sequence.iter().map(|b| b.dur_ms as u64).sum()
    }

    // ── The policy table ────────────────────────────────────────────────────

    #[test]
    fn gap_is_the_historic_thirty_milliseconds() {
        // 30 ms is the value the T-Deck has always played; changing it is an
        // audible change on BOTH boards, so it has to be deliberate.
        assert_eq!(GAP_MS, 30);
    }

    #[test]
    fn every_event_stream_matches_the_historic_i2s_output() {
        assert_eq!(
            HISTORIC_I2S_STREAM.len(),
            ALL_NOTIF_EVENTS.len(),
            "the table must cover every NotifEvent, including any added later",
        );
        for (event, expected) in HISTORIC_I2S_STREAM {
            assert_eq!(
                steps(*event),
                *expected,
                "audible pattern changed for {event:?} — this alters what the \
                 T-Deck's I2S sink feeds the speaker",
            );
        }
        for event in ALL_NOTIF_EVENTS {
            assert!(
                HISTORIC_I2S_STREAM.iter().any(|(e, _)| e == event),
                "{event:?} is missing from the pinned stream table",
            );
        }
    }

    #[test]
    fn every_stream_alternates_tone_gap_and_ends_in_silence() {
        for event in ALL_NOTIF_EVENTS {
            let seq = tone_sequence(*event);
            let flat = steps(*event);
            assert_eq!(flat.len(), seq.len() * 2);
            for (i, (freq, dur)) in flat.iter().enumerate() {
                assert!(*dur > 0, "{event:?} step {i} has zero duration");
                if i % 2 == 0 {
                    assert!(*freq > 0, "{event:?} step {i} is not a tone");
                    assert_eq!(*freq, seq[i / 2].freq_hz, "{event:?} step {i}");
                } else {
                    assert_eq!(*freq, 0, "{event:?} step {i} must be a gap");
                    assert_eq!(*dur, GAP_MS);
                }
            }
            assert_eq!(
                flat.last().map(|(freq, _)| *freq),
                Some(0),
                "{event:?} must end with silence",
            );
        }
    }

    #[test]
    fn total_duration_is_bursts_plus_one_gap_each() {
        for (event, expected) in HISTORIC_I2S_STREAM {
            let seq = tone_sequence(*event);
            let stream_ms: u32 = expected.iter().map(|(_, dur)| *dur).sum();
            assert_eq!(total_duration_ms(seq), stream_ms, "{event:?}");
            let burst_ms: u32 = seq.iter().map(|b| b.dur_ms).sum();
            assert_eq!(
                total_duration_ms(seq),
                burst_ms + seq.len() as u32 * GAP_MS,
                "{event:?}",
            );
        }
    }

    #[test]
    fn tone_frequencies_stay_inside_the_notification_band() {
        // 220 Hz (PinError's low tone) … 1320 Hz (IncomingDm's chirp): inside
        // the 8 kHz I2S sample rate's Nyquist limit, and inside the range the
        // kit's ~4 kHz-resonant piezo reproduces at usable volume.
        for event in ALL_NOTIF_EVENTS {
            for burst in tone_sequence(*event) {
                assert!(
                    (200..=2_000).contains(&burst.freq_hz),
                    "{event:?} tone {} Hz is outside the notification band",
                    burst.freq_hz,
                );
            }
        }
    }

    // ── Which events make a sound ──────────────────────────────────────────

    /// The event → audible table: the dispatcher's default preference and,
    /// with it, whether a pattern is queued. A change on either side is
    /// user-visible on every board.
    const DEFAULT_AUDIBLE: &[(NotifEvent, bool)] = &[
        (NotifEvent::IncomingDm, true),
        (NotifEvent::IncomingGroupMsg, true),
        (NotifEvent::DmAcked, false),
        (NotifEvent::ChannelAcked, false),
        (NotifEvent::Provisioned, true),
        (NotifEvent::TelemetryResponse, false),
        (NotifEvent::PinError, true),
        (NotifEvent::PinSuccess, true),
    ];

    #[test]
    fn default_audible_table_is_pinned() {
        assert_eq!(DEFAULT_AUDIBLE.len(), ALL_NOTIF_EVENTS.len());
        let prefs = NotifPrefs::default();
        for (event, audible) in DEFAULT_AUDIBLE {
            assert_eq!(
                prefs.pref_for(*event).audible,
                *audible,
                "default audible preference changed for {event:?}",
            );
            let mut d = NotifDispatcher::new(NotifPrefs::default());
            d.fire(*event, 0, false);
            assert_eq!(
                d.take_tones().is_some(),
                *audible,
                "dispatcher enqueue mismatch for {event:?}",
            );
        }
        for event in ALL_NOTIF_EVENTS {
            assert!(DEFAULT_AUDIBLE.iter().any(|(e, _)| e == event));
        }
    }

    #[test]
    fn an_audible_event_always_has_a_non_silent_pattern() {
        for (event, audible) in DEFAULT_AUDIBLE {
            if !*audible {
                continue;
            }
            let seq = tone_sequence(*event);
            assert!(!seq.is_empty(), "{event:?} is audible but has no tones");
            assert!(
                audible_steps(seq).any(|step| step.freq_hz > 0),
                "{event:?} is audible but every step is silence",
            );
        }
    }

    // ── Player: ordering, timing, "always ends" ────────────────────────────

    #[test]
    fn player_new_is_silent_and_inactive() {
        let mut p = Player::new();
        assert!(!p.is_active());
        assert_eq!(p.poll(0), None);
        assert_eq!(p.poll(u64::MAX / 2), None);
        assert_eq!(p.ends_at_ms(), None);
    }

    #[test]
    fn player_start_on_an_empty_sequence_is_silence() {
        let mut p = Player::new();
        assert_eq!(p.start(&[], 0), Output::Silence);
        assert!(!p.is_active());
        assert_eq!(p.poll(1), None);
    }

    #[test]
    fn player_emits_every_step_in_order_at_one_millisecond_ticks() {
        for (event, expected) in HISTORIC_I2S_STREAM {
            let mut p = Player::new();
            let mut now = 0u64;
            let mut applied: Vec<(u64, Output)> = vec![(0, p.start(tone_sequence(*event), 0))];
            assert_eq!(
                p.ends_at_ms(),
                Some(total_duration_ms(tone_sequence(*event)) as u64)
            );
            while p.is_active() {
                now += 1;
                if let Some(out) = p.poll(now) {
                    applied.push((now, out));
                }
                assert!(now < 10_000, "{event:?} never finished");
            }
            // One entry per step, at exactly the cumulative step boundary,
            // plus the terminal silence that closes the sequence.
            let total = total_duration_ms(tone_sequence(*event)) as u64;
            assert_eq!(applied.len(), expected.len() + 1, "{event:?}");
            let mut at = 0u64;
            for (i, ((freq, dur), (when, out))) in expected.iter().zip(applied.iter()).enumerate() {
                assert_eq!(*when, at, "{event:?} step {i} applied at the wrong time");
                let want = if *freq == 0 {
                    Output::Silence
                } else {
                    Output::Tone { freq_hz: *freq }
                };
                assert_eq!(*out, want, "{event:?} step {i}");
                at += *dur as u64;
            }
            assert_eq!(applied.last(), Some(&(total, Output::Silence)));
            assert_eq!(now, total);
            assert!(!p.is_active());
        }
    }

    #[test]
    fn player_reaches_silence_at_every_tick_period_for_every_event() {
        for event in ALL_NOTIF_EVENTS {
            let seq = tone_sequence(*event);
            let total = total_duration_ms(seq) as u64;
            for &tick in TICK_PERIODS_MS {
                let mut p = Player::new();
                let mut now = 0u64;
                // The output currently in force, and since when.
                let mut out = p.start(seq, 0);
                let mut applied_at = 0u64;
                let mut energised_ms = 0u64;
                let mut iterations = 0;
                while p.is_active() {
                    now += tick;
                    iterations += 1;
                    assert!(iterations < 10_000, "{event:?} tick {tick}: never finished");
                    if let Some(next) = p.poll(now) {
                        if let Output::Tone { .. } = out {
                            energised_ms += now - applied_at;
                        }
                        out = next;
                        applied_at = now;
                    }
                }
                if let Output::Tone { .. } = out {
                    energised_ms += now - applied_at;
                }
                // The terminal action is silence, no later than one tick after
                // the sequence's scheduled end.
                assert_eq!(out, Output::Silence, "{event:?} tick {tick}");
                assert!(
                    now >= total,
                    "{event:?} tick {tick}: finished before the scheduled end",
                );
                assert!(
                    now <= total + tick,
                    "{event:?} tick {tick}: tone ran {}ms past the scheduled end",
                    now - total,
                );
                // Energised time is bounded by the pattern's own tone time plus
                // at most one tick of boundary quantisation PER TONE (each
                // tone's ending poll can be up to one tick late): lateness
                // shortens or fully skips tone windows, it never creates new
                // ones.
                let bound = tone_ms(seq) + seq.len() as u64 * tick;
                assert!(
                    energised_ms <= bound,
                    "{event:?} tick {tick}: energised {energised_ms}ms > bound {bound}ms",
                );
            }
        }
    }

    #[test]
    fn player_late_poll_silences_and_skips_instead_of_stretching() {
        let seq = tone_sequence(NotifEvent::PinError); // 330/200 gap 220/300 gap
        let total = total_duration_ms(seq) as u64;
        let mut p = Player::new();
        assert_eq!(p.start(seq, 1_000), Output::Tone { freq_hz: 330 });
        assert_eq!(p.ends_at_ms(), Some(1_000 + total));
        // 210 ms in: the first tone (200 ms) is over and the 30 ms gap is in
        // force — the tone must not be stretched to cover it.
        assert_eq!(p.poll(1_210), Some(Output::Silence));
        // 240 ms in: the second tone is what the hardware should show.
        assert_eq!(p.poll(1_240), Some(Output::Tone { freq_hz: 220 }));
        // A poll far past the whole sequence: one silence, then inactive.
        assert_eq!(p.poll(1_000 + total + 5_000), Some(Output::Silence));
        assert!(!p.is_active());
        assert_eq!(p.poll(1_000 + total + 5_001), None);
    }

    #[test]
    fn player_poll_before_the_deadline_has_nothing_to_do() {
        let mut p = Player::new();
        p.start(tone_sequence(NotifEvent::PinSuccess), 0);
        assert_eq!(p.poll(0), None);
        assert_eq!(p.poll(99), None); // first burst is 100 ms
        assert_eq!(p.poll(100), Some(Output::Silence)); // the 30 ms gap
    }

    #[test]
    fn player_restart_replaces_the_sequence_in_flight() {
        let first = tone_sequence(NotifEvent::PinError);
        let second = tone_sequence(NotifEvent::IncomingDm);
        let mut p = Player::new();
        p.start(first, 0);
        assert_eq!(p.poll(210), Some(Output::Silence)); // first burst is over
                                                        // A second notification arrives mid-play: the player switches outright.
        assert_eq!(p.start(second, 250), Output::Tone { freq_hz: 880 });
        assert_eq!(p.poll(370), Some(Output::Silence)); // gap of the NEW sequence
        assert_eq!(p.poll(400), Some(Output::Tone { freq_hz: 1320 }));
        assert!(p.is_active());
        // …and the replacement still ends, on its own schedule.
        assert_eq!(
            p.poll(250 + total_duration_ms(second) as u64),
            Some(Output::Silence),
        );
        assert!(!p.is_active());
    }

    #[test]
    fn player_silence_is_idempotent_and_terminal() {
        let mut p = Player::new();
        p.start(tone_sequence(NotifEvent::Provisioned), 10);
        assert_eq!(p.silence(), Output::Silence);
        assert!(!p.is_active());
        assert_eq!(p.silence(), Output::Silence);
        assert_eq!(p.poll(1_000_000), None);
    }

    #[test]
    fn player_reaches_silence_under_adversarial_poll_timing() {
        // Deterministic pseudo-random polling: zero-length gaps (repeated
        // timestamps), irregular ones, and jumps larger than a whole sequence
        // — the class of schedule a busy UI loop actually produces. Every
        // event, every seed, must end silent and inactive, and must never be
        // told to sound a tone after the scheduled end.
        let mut seed = 0x5eed_u64;
        let mut rng = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed >> 33
        };
        for event in ALL_NOTIF_EVENTS {
            let seq = tone_sequence(*event);
            let total = total_duration_ms(seq) as u64;
            for _ in 0..64 {
                let mut p = Player::new();
                let mut now = 0u64;
                let mut out = p.start(seq, 0);
                let mut iterations = 0;
                while p.is_active() {
                    let step = match rng() % 8 {
                        0 => 0,
                        1 => 1,
                        2 => 3,
                        3 => 7,
                        4 => 16,
                        5 => 50,
                        6 => 137,
                        _ => 2_000,
                    };
                    now += step;
                    iterations += 1;
                    assert!(iterations < 10_000, "{event:?}: never finished");
                    if let Some(next) = p.poll(now) {
                        if now > total {
                            assert_eq!(
                                next,
                                Output::Silence,
                                "{event:?}: tone after the scheduled end",
                            );
                        }
                        out = next;
                    }
                }
                assert_eq!(out, Output::Silence, "{event:?}: ended energised");
                assert!(now >= total, "{event:?}: ended before the scheduled end");
            }
        }
    }

    // ── Sample generator (unchanged behaviour, kept pinned) ────────────────

    #[test]
    fn square_wave_sample_silence_is_always_zero() {
        for i in [0u32, 1, 2, 100] {
            assert_eq!(square_wave_sample(i, 0, 8_000, 16_384), 0);
        }
    }

    #[test]
    fn square_wave_sample_alternates_high_then_low_per_cycle() {
        // freq_hz=1000 @ sample_rate=8000 => samples_per_cycle = 8: first
        // half of each 8-sample cycle is +amplitude, second half -amplitude.
        let amplitude = 16_384i16;
        let expected = [
            amplitude, amplitude, amplitude, amplitude, -amplitude, -amplitude, -amplitude,
            -amplitude,
        ];
        for (i, &want) in expected.iter().enumerate() {
            assert_eq!(
                square_wave_sample(i as u32, 1_000, 8_000, amplitude),
                want,
                "sample {i} of an 8-sample cycle",
            );
        }
        // Cycle repeats: sample 8 matches sample 0.
        assert_eq!(square_wave_sample(8, 1_000, 8_000, amplitude), amplitude);
    }

    #[test]
    fn square_wave_sample_never_panics_above_nyquist() {
        // freq_hz > sample_rate_hz would drive samples_per_cycle to 0 without
        // the `.max(2)` guard (mod-by-zero panic). Not reachable from the
        // current tone_sequence() table, but must stay safe regardless.
        let _ = square_wave_sample(0, 50_000, 8_000, 16_384);
    }
}
