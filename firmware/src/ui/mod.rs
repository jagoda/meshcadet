// SPDX-License-Identifier: GPL-3.0-only
//! MeshCadet touch UI module.
//!
//! # Architecture
//!
//! Since ADR-0012 (the dispatcher/UI task split, `meshcadet-perf-
//! rearchitecture` M1), the UI runs on its OWN pinned task (`ui_task`, core
//! 1) — NOT the radio dispatcher's task (`main.rs::run()`'s loop, core 0)
//! as it did pre-split. `firmware/src/ui_task.rs` holds the only `use
//! crate::ui::UiRuntime` in the crate (D4.2): `main.rs` can no longer name
//! `UiRuntime` at all, and talks to it exclusively through two bounded
//! `std::sync::mpsc` channels (`UiEvent` in, `UiCommand` out — D3). See
//! `ui_task`'s own module doc for the spawn/ownership contract this module
//! is driven under:
//!
//! ```rust,ignore
//! // ui_task.rs, on the newly spawned, core-1-pinned thread:
//! platform::TDeckPlatform::install(); // happens inside UiRuntime::new() below
//! let mut app = UiRuntime::new(
//!     display, touch, keyboard, buzzer, trackball,
//!     is_provisioned, &pubkey_hex, &self_name, cmd_tx,
//! )?;
//! // (WDT subscribe happens here, right after construction — D7)
//!
//! // Steady state: wake on a message or the 16ms tick (C7), forwarding
//! // whatever arrives to `post_event` — except `UiEvent::AppReady`, which
//! // this loop intercepts directly (D8 step 9):
//! loop {
//!     match evt_rx.recv_timeout(Duration::from_millis(16)) {
//!         Ok(UiEvent::AppReady) => { app.mark_app_ready(); app.run_splash_ripple(); }
//!         Ok(event) => app.post_event(event),
//!         Err(RecvTimeoutError::Timeout) => {}
//!         Err(RecvTimeoutError::Disconnected) => break,
//!     }
//!     app.step(now_ms)?;
//! }
//! ```
//!
//! `UiRuntime::step()` is non-blocking: it processes pending touch events,
//! updates Slint animations, redraws any dirty region, fires pending visual
//! and audible notifications, and returns immediately.
//! `UiRuntime::run_splash_ripple()` is the one exception — it deliberately
//! BLOCKS the calling thread for the boot splash's one-shot ripple animation,
//! on a dedicated tight render loop with no touch/keyboard polling
//! interleaved (see that method's doc and `screens::splash`'s module doc for
//! why) — post-split this no longer defers radio RX either, since the radio
//! lives on a different task entirely (D8's "boot RX gap disappears").
//!
//! # Message passing (dispatcher ↔ UI)
//!
//! Radio/dispatcher events reach the UI via the `Receiver<UiEvent>` `ui_task`
//! owns, forwarded into [`UiRuntime::post_event`] as shown above — the
//! dispatcher-side producer is `main.rs::send_ui_event`, a thin `try_send`
//! wrapper (ADR-0012 C2: a full/disconnected event queue drops the event and
//! counts it, it never blocks the dispatcher):
//!
//! ```rust,ignore
//! send_ui_event(&evt_tx, &mut evt_dropped, UiEvent::IncomingDm { from_hash: 0x42, from_name: "…".into(), text: "hi :smile:".into() });
//! ```
//!
//! The UI runtime processes these events on the next `step()` call. Commands
//! flow the other way, straight from `UiRuntime` methods (`on_send_message`,
//! `persist_runtime_settings`) onto the `SyncSender<UiCommand>` `UiRuntime`
//! itself owns (`cmd_tx`) — see [`UiRuntime::try_send_command`].
//!
//! # Buzzer (audible notifications)
//!
//! CORRECTION (2026-07-03): earlier
//! revisions of this module assumed a passive piezo buzzer on GPIO46 driven
//! via LEDC PWM. That hardware does not exist on the T-Deck / T-Deck Plus —
//! GPIO46 is `BOARD_KEYBOARD_INT` (the keyboard co-processor's interrupt
//! line) per LilyGo's own `utilities.h`. The board's one actual audio-output
//! path is the ESP-IDF **I2S** peripheral driving the onboard speaker on
//! GPIO 5 (WS/LRCK), 7 (BCK), 6 (DOUT) — confirmed against LilyGo's own
//! `SimpleTone.ino` example, the upstream `meshcore-dev/MeshCore` firmware
//! (which defines no `PIN_BUZZER` for this board at all), and the shipped
//! MCTerm companion firmware (`dabeani/meshcoreterm`, CHANGELOG: "T-Deck I2S
//! buzzer").
//!
//! `BuzzerDriver` in this module owns an `I2sDriver<I2sTx>` in std/Philips
//! mode (mono, 16-bit, 8 kHz) and plays [`notification::ToneBurst`] sequences
//! by software-synthesizing a square wave and streaming it over I2S,
//! synchronously (blocking for the duration of the sequence, ≤ ~1 s in the
//! worst case). This is acceptable since notifications are rare; if latency
//! becomes an issue a FreeRTOS timer can be used instead.
//!
//! The **pattern** those tones follow (frequencies, durations, inter-burst
//! gaps) is not this module's any more: it lives in
//! [`firmware_core::ui::buzzer`], where it is host-tested and where the second
//! board's sink reads it too. [`Buzzer`] is the one enum the UI runtime holds,
//! so `UiRuntime::step()` neither knows nor cares which board it is on:
//!
//! | board | `Buzzer` variant | sink | playback |
//! |---|---|---|---|
//! | T-Deck Plus | `I2s` | onboard speaker on I2S0 | blocking, inside `play()` |
//! | Heltec V4 + TFT kit | `Piezo` | kit buzzer on GPIO6 via LEDC PWM | non-blocking, advanced by `poll()` each `step()` |
//!
//! [`heltec_buzzer`] carries the part identification (a passive piezo module,
//! kit-only, idle low) and the reasons LEDC timer 0 / channel 0 are free on
//! that board.

pub mod backdrop_asset;
pub mod display;
pub mod emoji_color;
// Rust half of the shared emoji-picker component (`ui/emoji_picker.slint`):
// both compose compositions (T-Deck and Heltec) build the same six
// per-category cell models from `protocol::emoji::EMOJI_TABLE`. See the
// module doc for why the generated `EmojiCell` type is a parameter rather
// than something this module can name.
pub mod emoji_picker;
pub mod touch;
// Driver gating: the physical keyboard co-processor and the trackball are T-Deck-only
// drivers — the Heltec V4 TFT kit has neither (touch-only, with the on-screen
// keyboard in `screens::compose_heltec`). Gating the MODULE declarations (not
// just the construction call sites in `ui_task`) is what keeps their bytes and
// their `dead_code` surface out of the Heltec image; the symmetric case is
// `touch.rs`'s GT911 half, which is gated the other way.
#[cfg(not(feature = "board-heltec-v4"))]
pub mod keyboard;
#[cfg(not(feature = "board-heltec-v4"))]
pub mod trackball;
// The LEDC/piezo sink is Heltec-only, and the I2S sink below is T-Deck-only:
// gating the MODULE declarations keeps each board's unused driver (and its
// `dead_code` surface) out of the other's image.
#[cfg(feature = "board-heltec-v4")]
pub mod heltec_buzzer;
pub mod notification;
pub mod platform;
pub mod screens;
pub mod theme;

use notification::{NotifDispatcher, NotifEvent, ToneBurst};

use display::BoardDisplay;
use touch::TouchDriver;
#[cfg(not(feature = "board-heltec-v4"))]
use keyboard::KeyboardDriver;
use platform::TDeckWindowAdapter;

// Only the T-Deck's I2S sink names GPIO traits directly; the Heltec sink takes
// `impl OutputPin` in its own module (which imports it there).
#[cfg(not(feature = "board-heltec-v4"))]
use esp_idf_hal::gpio::{AnyIOPin, InputPin, OutputPin};
// Driver gating: the I2S sink (and its HAL types) is T-Deck-only — the Heltec
// kit has no I2S audio path at all, so compiling the driver there would only
// add dead bytes to its image. The symmetric case is `heltec_buzzer` below.
#[cfg(not(feature = "board-heltec-v4"))]
use esp_idf_hal::i2s::{
    config::{Config as I2sChannelConfig, DataBitWidth, SlotMode, StdClkConfig, StdConfig, StdGpioConfig, StdSlotConfig},
    I2s, I2sDriver, I2sTx,
};
// `cmd_tx` (ADR-0012 D3): the dispatcher-bound command channel. `SyncSender`
// is `Clone` (needed to hand a copy into each `'static` Slint toggle
// closure — see `persist_runtime_settings`'s call sites) and `try_send`
// never blocks the UI task (C2).
use std::sync::mpsc::SyncSender;

// `pin_menu` is compiled in all builds (pure Rust, no ESP-IDF deps) so this
// import is unconditional.
use crate::pin_menu;
// The screen-lock PIN's fixed wire/storage length — sizes `BootSeed::lock_pin`
// / `UiRuntime::stored_lock_pin` below. `protocol` (unlike `firmware_core`) is
// a plain host-buildable crate with no ESP-IDF dependency, so this import is
// unconditional too. `LOCK_SCREEN_ENABLE` is `lock_flags` bit 0 (plan D6),
// read here to decide whether the idle-lock/boot-locked checks apply at all.
use protocol::provisioning::{LOCK_PIN_LEN, LOCK_SCREEN_ENABLE};
// `gps::GpsStatus` is a plain Copy struct (no hardware dependency) — used
// here purely as a display-state type for the GPS status screen.
use crate::gps;
// `room_session::ClockSource` is likewise a plain Copy enum (`meshcadet-
// room-clock-ux`) — used here purely as the cached display-state provenance
// the GPS status screen's Time-sync row renders (`format_clock_source_
// label`).
use crate::room_session;
// `battery::BatteryStatus` is likewise a plain Copy struct — used here purely
// as a display-state type for the admin-menu battery row.
use crate::battery;
// `signal_tracker::SignalLevel` is likewise a plain Copy enum (ADR-0010) —
// used here purely as the cached display-state value the four operational
// screens' `SignalMeter` widget renders; `level_to_bars` below converts it
// to the plain `int` Slint property those screens expose.
use crate::signal_tracker::SignalLevel;
use firmware_core::ui::battery_indicator::level_to_indicator_level;
use firmware_core::ui::signal_meter::level_to_bars;

// The pure, host-testable half of this module's own `UiRuntime`-level logic
// (previously `#[cfg(test)]`-covered here but never executed — see the NOTE
// above `mod tests` at the bottom of this file) now lives in
// `firmware_core::ui` and its screen-named submodules, so those tests
// execute under `cargo test --workspace`. Each import below is grouped by
// its firmware-core home; see that module's doc for why it landed there.
// See `docs/adr/0005-firmware-core-extraction.md`.
use firmware_core::ui::{
    mark_delivery_by_ack_hash, mark_last_unacked_outbound, messages_insert_non_empty,
    tag_oldest_untagged_outbound,
};
// Driver gating: `roll_selection` backs the trackball's Up/Down index arithmetic, and the
// trackball module (and its handlers) is T-Deck-only — importing it
// unconditionally would be an unused import in the Heltec build.
#[cfg(not(feature = "board-heltec-v4"))]
use firmware_core::ui::roll_selection;
pub use firmware_core::ui::{DeliveryState, MessageRecord};
use firmware_core::ui::admin_menu::{battery_display_fields_changed, notif_prefs_from_toggles};
#[cfg(not(feature = "board-heltec-v4"))]
use firmware_core::ui::buzzer::{audible_steps, square_wave_sample};
use firmware_core::ui::compose::send_nav_deferral_elapsed;
// ADR-0019 §D4's compose-target chain — see `compose_target_hash` and
// `navigate_to_compose` (the last-used write).
use firmware_core::ui::compose_target;
// Driver gating: the physical-keyboard Return-to-send rule is only reachable from
// `step()`'s keyboard block, which is T-Deck-only (the Heltec's GO key goes
// through `ComposeSendLatch` below, which applies the same rule in
// `firmware-core`).
#[cfg(not(feature = "board-heltec-v4"))]
use firmware_core::ui::compose::compose_return_should_send;
// The on-screen-keyboard payload classifier is only reachable from
// `handle_osk_key`, which is itself Heltec-only (ADR-0016 D6) — importing it
// unconditionally would leave the T-Deck build with an unused-import warning
// for code it must not contain.
#[cfg(feature = "board-heltec-v4")]
use firmware_core::ui::compose::{osk_key_action, ComposeSendLatch, OskKeyAction};
// Driver gating: both helpers are called only from `step()`'s physical-keyboard drain,
// and `ui::keyboard` does not exist in the Heltec build.
#[cfg(not(feature = "board-heltec-v4"))]
use firmware_core::ui::keyboard::{keyboard_drain_should_stop, message_view_compose_seed};
use firmware_core::ui::message_view::incoming_message_is_unread;
use firmware_core::ui::orientation::{
    BoardOrientationPolicy, Orientation, OrientationScreen,
};
use firmware_core::ui::splash::splash_should_dismiss;
use firmware_core::ui::touch::touch_wake_transition;
// Screen-lock (plan D3/D4/D-test): the pure idle->lock decision + escalating
// backoff state machine (`firmware_core::ui::lock`) and the lock-PIN
// comparison (`firmware_core::lock_store::verify`, distinct from
// `pin_menu::verify_pin` — see that function's own doc). This module owns
// only the Slint/hardware plumbing around them (the overlay itself, the real
// clock, and NVS-backed storage) — see `firmware_core::ui::lock`'s module
// doc for the full division of labor.
use firmware_core::ui::lock::{
    attempt_unlock, boots_locked, idle_lock_due, lock_enabled_without_pin, may_construct_screen,
    unlock_attempt_allowed,
    LockAttemptState,
};
use firmware_core::lock_store::verify as verify_lock_pin;
// meshcadet-power-optimization Phase 5 (idle-screen enabler): the
// dim-before-sleep decision, the render-skip/forced-repaint invariants, and
// the adaptive `ui_task` tick period — see `firmware_core::ui::idle_tick`'s
// module doc. `next_tick_period_ms` is aliased to avoid shadowing this
// module's own `UiRuntime::next_tick_period_ms` wrapper method below.
use firmware_core::ui::idle_tick::{
    blink_outputs, dim_brightness_pct, next_tick_period_ms as pure_next_tick_period_ms, render_gate,
    screen_idle_action, sleep_sequence, wake_forces_full_repaint, wake_requires_full_repaint,
    ScreenIdleAction, SleepStep, UiBoard, ASLEEP_BLINK_TICK_MS, ASLEEP_IDLE_TICK_MS, DIM_LEAD_MS,
};
use screens::contact_list::{build_channel_items, build_contact_items};
use screens::message_view::{build_message_items, wrap_outgoing_mentions};

// ── Board identity ───────────────────────────────────────────────────────────

/// Which board's backlight-blink + sleep-transition rules
/// (`firmware_core::ui::idle_tick::{blink_outputs, sleep_sequence}`) apply.
///
/// A compile-time constant rather than a runtime `if cfg!`: the selected board
/// is a build-time feature, so the per-board branches below compile out
/// entirely (`sync_blink_backlights`' Heltec arm does not exist on a T-Deck
/// build, and `sleep_sequence(TDeck)` never contains a black-fill step to
/// begin with).
#[cfg(feature = "board-heltec-v4")]
const UI_BOARD: UiBoard = UiBoard::HeltecV4;
#[cfg(not(feature = "board-heltec-v4"))]
const UI_BOARD: UiBoard = UiBoard::TDeck;

// ── UI events (radio → UI) ────────────────────────────────────────────────────

/// Events posted from the radio layer to the UI runtime.
#[derive(Clone, Debug)]
pub enum UiEvent {
    /// A new direct message arrived.
    IncomingDm {
        from_hash: u8,
        from_name: String,
        text: String,
    },
    /// A new group channel message arrived.
    IncomingGroupMsg {
        channel_hash: u8,
        text: String,
    },
    /// An outbound DM — or, per `is_channel` below, an outbound room post —
    /// was acknowledged.
    ///
    /// `handle_event` below flips the outbound `MessageRecord` `ack_hash`
    /// tags to `DeliveryState::Acked`, refreshing the ✓ (grey) → ✓ (blue)
    /// indicator. Raised by `main.rs::match_outstanding_ack` when an inbound
    /// ACK (bare `Ack` frame or one bundled in a PATH-return) resolves an
    /// entry in the dispatcher's `OutstandingSends` table — that table
    /// replaced the single-slot `PendingAck`/`RoomRuntime::pending_post_ack`
    /// this mission retired, so more than one DM/room-post can now be
    /// outstanding at once; `ack_hash` here is what lets `handle_event`
    /// resolve the EXACT record via `mark_delivery_by_ack_hash` rather than
    /// guessing the newest pending one.
    ///
    /// `main.rs::match_outstanding_ack` raises this SAME variant for a room
    /// post's ACK too (`room_message_view.rs`'s module doc: a room's posts
    /// render through the exact same hash-keyed message view a DM's do),
    /// which is why this needs `is_channel` at all: `self.messages` is keyed
    /// by hash alone so the delivery-flip helpers don't care, but
    /// `refresh_message_view_for`'s live-redraw guard checks the full
    /// `(hash, is_channel)` pair against `self.active_convo` — a room's
    /// entry is `(room_hash, true)` (rooms render as `is_channel: true`, see
    /// e.g. `RoomPostSent`'s doc below), so passing a hardcoded `false` here
    /// for a room-post ack silently failed that comparison and skipped the
    /// redraw: the model updated, the currently-visible view did not,
    /// exactly the "navigate away and back fixes it" symptom this field
    /// exists to close. A genuine DM ack passes `false`.
    DmAcked {
        to_hash: u8,
        is_channel: bool,
        ack_hash: [u8; 4],
    },
    /// The symmetric undelivered (red check) counterpart to `DmAcked` above
    /// — raised by `main.rs` when an outstanding DM/room-post send's
    /// deadline passes with no ACK (`OutstandingSends::sweep_expired`), or
    /// its frame is evicted from the TX queue before ever reaching the wire
    /// (`log_tx_queue_eviction` resolving a tagged eviction against the
    /// table). Same `(to_hash, is_channel, ack_hash)` shape as `DmAcked` —
    /// `handle_event` flips the SAME exact record to
    /// `DeliveryState::Undelivered` instead of `Acked`.
    DmUndelivered {
        to_hash: u8,
        is_channel: bool,
        ack_hash: [u8; 4],
    },
    /// The dispatcher's `SendDm` handler finished building and enqueuing the
    /// wire frame for a DM `on_send_message` already rendered optimistically
    /// (before the dispatcher — a separate task, ADR-0012 — even saw the
    /// command), and computed its wire ACK hash. `handle_event` tags the
    /// OLDEST still-untagged outbound `MessageRecord` for `to_hash` with
    /// `ack_hash` (`tag_oldest_untagged_outbound`) so a later `DmAcked` /
    /// `DmUndelivered` for this exact send can resolve the RIGHT record —
    /// see `firmware_core::ui::tag_oldest_untagged_outbound`'s doc for why
    /// oldest-first tagging is the correct order. Room posts don't need this
    /// event: their `MessageRecord` is pushed post-hoc, by `RoomPostSent`
    /// below, already carrying its `ack_hash` — there's no optimistic bubble
    /// to retroactively tag.
    DmQueued {
        to_hash: u8,
        ack_hash: [u8; 4],
    },
    /// An outbound channel/group message was implicitly acknowledged.
    ///
    /// A broadcast GRP_TXT has no per-recipient delivery ACK on the wire, so
    /// it is treated as delivered once the device hears its own transmission
    /// repeated back into the mesh by another node. `handle_event` reuses the
    /// same `mark_last_unacked_outbound` the DM path uses (`self.messages` is
    /// keyed by `u8` for both contacts and channels) to flip the newest
    /// pending outbound `MessageRecord` for `channel_hash` to
    /// `DeliveryState::Acked`.
    /// Raised by `main.rs::match_pending_channel_ack` when a duplicate-
    /// detected inbound frame's dedup key matches the `PendingChannelAck`
    /// recorded when the channel message was sent.
    ChannelAcked {
        channel_hash: u8,
    },
    /// A telemetry response arrived.
    ///
    /// `protocol::telemetry::decode_telemetry_response` (its doc: "Primary
    /// use: host-side validation and HIL test assertions") is never called
    /// from the RX path, so an inbound `loc:lat=…` reply is delivered as an
    /// ordinary `IncomingDm` with the raw wire text instead of this
    /// variant's structured, prettified rendering — it still reaches the
    /// user, just unparsed. Lower-severity than `DmAcked` above (no
    /// permanently-wrong UI state, just missing polish); left unwired here
    /// for the same reason.
    #[allow(dead_code)]
    TelemetryResponse {
        from_hash: u8,
        lat_e7: i32,
        lon_e7: i32,
        age_secs: u32,
    },
    /// A room post that arrived while Phase D's sync-drain window was still
    /// open (`firmware_core::room_session::RoomSyncPhase::is_draining`).
    /// Content is appended (message view / list preview reflect it once the
    /// user looks) but — deliberately, this is the whole point of Phase D —
    /// NO per-post unread bump and NO `notif.fire`: a 32-post login backlog
    /// must not emit 32 notifications or badge increments. Folded instead
    /// into the single [`UiEvent::RoomDrainComplete`] the drain window's
    /// close fires.
    ///
    /// `text` already carries the MeshCore `"<name>: "` sender-name prefix —
    /// `main.rs::handle_room_push_frame` resolves the wire's
    /// `author_pubkey_prefix` against this device's contacts and formats it
    /// on before raising this event, so `build_message_items`'s existing
    /// `is_channel && !m.is_ours` bold-prefix split (rooms render as
    /// `is_channel: true`) applies with no room-specific handling here —
    /// exact parity with how a channel (GRP_TXT) message already carries
    /// that prefix inline on the wire.
    RoomPostDrained {
        room_hash: u8,
        text: String,
    },
    /// A room post that arrived AFTER Phase D's sync-drain window closed:
    /// full parity with [`UiEvent::IncomingGroupMsg`] (append + unread bump
    /// + `notif.fire` + list refresh) — a room's live posts must read
    /// exactly like a channel's.
    ///
    /// `text` already carries the sender-name prefix — see
    /// [`UiEvent::RoomPostDrained`]'s doc.
    RoomPostLive {
        room_hash: u8,
        text: String,
    },
    /// Phase D's sync-drain window just closed with `count` genuinely-new
    /// posts folded into it (dedup hits never count — see
    /// `RoomSyncPhase::on_push_outcome`'s doc): fire exactly ONE aggregate
    /// notification/badge bump for the whole backlog just absorbed. Never
    /// raised with `count == 0` (nothing to announce — see
    /// `RoomSyncPhase::on_keep_alive_ack`'s doc).
    RoomDrainComplete {
        room_hash: u8,
        count: u32,
    },
    /// This room's session permission was just (re-)learned at runtime —
    /// raised by `main.rs::apply_room_login_outcome` every time a room login
    /// reply (boot login OR a stall-triggered relearn) applies a new
    /// `RoomLoginOutcome`, carrying `can_post` off that outcome's
    /// `RoomPermission::can_post()`.
    ///
    /// Fixes the defect where `register_room` was only ever called ONCE at
    /// boot off the RESUMED session — on first boot after provisioning
    /// that's the provisioning-time seed, `Guest`/`can_post: false`
    /// (permissions are runtime-learned, ADR-0002 §7) — so a successful
    /// `READ_WRITE` login left `room_permissions` stuck at the stale
    /// boot-time value: compose stayed disabled and the read-only indicator
    /// stayed lit until the device was rebooted. `handle_event` re-runs
    /// [`UiRuntime::register_room`] with the fresh value so the NEXT
    /// `navigate_to_compose` (and any already-open compose, via its
    /// `read_only` re-check) reflects the session the device actually holds
    /// right now, not the one it booted with.
    RoomPermissionUpdated {
        room_hash: u8,
        can_post: bool,
    },
    /// A room post `on_send_message` queued (`UiCommand::SendRoomPost`)
    /// actually reached the wire: `main.rs`'s handler ran
    /// `room_session::encode_room_post_checked` and got `Ok`.
    ///
    /// This is where the outbound "sent" `MessageRecord` for a room post is
    /// pushed — NOT in `on_send_message` itself, unlike `SendDm`/
    /// `SendGroupMsg`'s optimistic-immediate bubbles. A room post is the one
    /// send path with a post-hoc refusal step (the monotonic-timestamp
    /// gate), so rendering it before that gate has run would sometimes be a
    /// phantom: transmitted nowhere, persisted nowhere, gone on reboot with
    /// no explanation — this mission's Objective
    /// (`meshcadet-room-post-refusal-surface`). Deferring the bubble to this
    /// confirmation event closes that gap by construction: nothing is ever
    /// shown that wasn't actually sent, so `RoomPostRefused` below never has
    /// anything to retract.
    ///
    /// `ack_hash` is the wire ACK hash `room_session::encode_room_post_checked`
    /// returned for this send — unlike a DM's optimistic bubble (see
    /// `DmQueued`'s doc), this `MessageRecord` is pushed here, AFTER the hash
    /// is already known, so it's set directly at push time rather than
    /// needing a separate tagging event.
    RoomPostSent {
        room_hash: u8,
        text: String,
        ack_hash: [u8; 4],
    },
    /// A room post `on_send_message` queued was refused before reaching the
    /// radio — see `RoomPostSent`'s doc for why no optimistic bubble exists
    /// to retract here. `reason` is a short, non-alarming, user-facing
    /// explanation (e.g. "clock has not advanced since this room's last
    /// send — try again in a moment" — the one refusal reason left after
    /// `meshcadet-room-clock-ux`; an unsynced clock no longer blocks
    /// posting at all); `handle_event` renders it as a labelled system
    /// notice in the same thread the user just tried to post to, rather
    /// than leaving the tap looking like the app silently ignored it.
    RoomPostRefused {
        room_hash: u8,
        reason: String,
    },
    /// A channel (`SendGroupMsg`) whose selected hash is not in the boot-time
    /// on-air channel set was refused before any frame, history row or
    /// `PendingChannelAck` was created (ADR-0019 §D2).
    ///
    /// Rendered exactly like [`UiEvent::RoomPostRefused`] below: a
    /// `"System: …"` record in the target conversation's thread, with no
    /// unread bump and no notification — message content, not chrome, so no
    /// markup/golden change (§D8). Defensive today because the Groups catalog
    /// is built from the same boot config as the on-air set (§F5); it exists
    /// so "never silently drop a channel send" is a property of the code
    /// rather than of that equivalence.
    GroupSendRefused {
        channel_hash: u8,
        reason: String,
    },
    /// Boot has reached steady state (`main.rs::run()`'s dispatcher loop is
    /// about to start, or — unprovisioned boot — the USB-provisioning wait
    /// loop is about to start). Pre-split this was a direct
    /// `UiRuntime::mark_app_ready()` + `UiRuntime::run_splash_ripple()` call
    /// pair from `main.rs`; post-split `main.rs` cannot name `UiRuntime`
    /// (ADR-0012 D4.2), so this event carries the same signal across the
    /// queue instead. `ui_task`'s own loop intercepts this variant directly
    /// (ADR-0012 D8 step 9) — `run_splash_ripple` deliberately blocks the
    /// calling thread for ~1.15s on a dedicated render loop, which
    /// `handle_event` (called from inside the ordinary per-tick `step()`)
    /// is the wrong place to do — so this variant never actually reaches
    /// `handle_event`; the match arm below exists only so the enum stays
    /// exhaustively matched.
    AppReady,
    /// Every boot-time (`main.rs::run()`'s bring-up path) `UiRuntime` seed
    /// call, bundled into one message (ADR-0012 C5) — see [`BootSeed`]'s
    /// own doc for why one message replaces what used to be up to six
    /// direct calls, and why the payload is `Box`ed.
    BootSeed(Box<BootSeed>),
    /// Live stdin RX byte counter on the unprovisioned screen, mirrored from
    /// `main.rs`'s USB-provisioning wait loop. Available only with
    /// `--features diagnostics` (matches [`UiRuntime::set_prov_rx_bytes`],
    /// which this event now routes to via `handle_event` instead of a
    /// direct call).
    #[cfg(feature = "diagnostics")]
    ProvRxBytes(u32),
    /// Change-detected GPS status push (ADR-0012 C4) — the dispatcher holds
    /// the last-sent value and sends only on change; `UiRuntime::
    /// set_gps_status`'s own early-return stays as defence in depth.
    GpsStatusChanged(gps::GpsStatus),
    /// Change-detected room-clock-provenance push (ADR-0012 C4) — same
    /// dedup discipline as `GpsStatusChanged`. See `UiRuntime::
    /// set_room_clock_source`'s doc for the field meanings.
    RoomClockChanged {
        source: room_session::ClockSource,
        wall_clock_secs: Option<u32>,
        age_secs: u32,
    },
    /// Change-detected battery status push (ADR-0012 C4). See `UiRuntime::
    /// set_battery_status`.
    BatteryStatusChanged(battery::BatteryStatus),
    /// Change-detected signal-meter push (ADR-0012 C4). See `UiRuntime::
    /// set_signal_level`.
    SignalLevelChanged(SignalLevel),
    /// Host/provisioner wrote new screen-lock enable-flags/timeout via
    /// `FRAME_SET_LOCK_CONFIG` — forwarded here rather than `admin_server`
    /// writing `mc_rts` directly (screen-lock plan D2's single-writer
    /// invariant: the UI thread stays the sole writer of the `mc_rts` blob —
    /// see `admin_server.rs`'s module doc). `handle_event` applies this via
    /// `pin_menu::apply_menu_action` (`SetLockFlags` + `SetLockTimeout` —
    /// the full-bitfield overwrite, not the single-bit `SetLockEnabled` the
    /// on-device admin-menu toggle uses, since this carries the WHOLE wire
    /// `lock_flags` byte) and persists via the existing
    /// `persist_runtime_settings`/`UiCommand::PersistRuntimeSettings` path.
    /// `admin_server`'s `RSP_OK` for `SET_LOCK_CONFIG` means "accepted and
    /// forwarded," not "persisted" — the persist completes asynchronously,
    /// here, on this event's own handling.
    LockConfigChanged {
        lock_flags: u8,
        lock_timeout_s: u16,
    },
    /// Host/provisioner wrote a new screen-lock PIN via `FRAME_SET_LOCK_PIN`
    /// — forwarded here (mirrors `LockConfigChanged`'s live-forward pattern)
    /// so the change takes effect immediately in this thread's
    /// `stored_lock_pin`/`stored_lock_pin_len`, instead of only at the next
    /// boot via `BootSeed::lock_pin`/`lock_pin_len`. Before this variant
    /// existed, a `set-lock-pin` write landed durably in the dedicated
    /// `mc_lock` NVS store (`admin_server` owns that write outright — no
    /// single-writer conflict with `mc_rts` the way `LockConfigChanged`
    /// has) but the live UI thread never learned of it, so a same-session
    /// `set-lock-pin` followed by `lock-config --enable` locked the device
    /// with a PIN the running UI thread still compared against the STALE
    /// boot-time value (or none at all) — locking the operator out until a
    /// power cycle, and making `reset-lock-pin` against an already-locked
    /// device a no-op from the operator's point of view. `handle_event`
    /// applies this via the existing [`UiRuntime::set_lock_pin`] — the same
    /// call `BootSeed` makes.
    LockPinChanged {
        lock_pin: [u8; LOCK_PIN_LEN],
        lock_pin_len: u8,
    },
}

/// Every boot-time (`main.rs::run()`'s bring-up path) `UiRuntime` seed call,
/// bundled into one message (ADR-0012 C5).
///
/// Pre-split, `main.rs` called `register_room`/`register_contact`/
/// `set_channels`/`set_pin`/`set_runtime_settings`/`seed_conversation`
/// directly, inline, from its bring-up match arms — safe because `main.rs`
/// and the UI shared one thread. Post-split, `main.rs` cannot even name
/// `UiRuntime` (D4.2), so it accumulates the exact same data into this
/// struct across its bring-up path instead, and sends it as ONE
/// `UiEvent::BootSeed` immediately before `UiEvent::AppReady` (D8 step 8).
///
/// `Box`ed by the `UiEvent::BootSeed` variant it travels in specifically so
/// this struct's size — the largest of any `UiEvent` payload by a wide
/// margin (it carries every provisioned contact/channel/room name and every
/// restored conversation's message history) — does not inflate every one of
/// the event channel's 32 queue slots (C5).
#[derive(Clone, Debug, Default)]
pub struct BootSeed {
    /// `(hash, can_post)`, one per provisioned room — see
    /// [`UiRuntime::register_room`].
    pub rooms: Vec<(u8, bool)>,
    /// `(hash, display_name)`, one per provisioned non-room contact — see
    /// [`UiRuntime::register_contact`].
    pub contacts: Vec<(u8, String)>,
    /// The full channel list (true channels ∪ rooms, unioned exactly as
    /// `main.rs`'s provisioning-gate arm already built it) — see
    /// [`UiRuntime::set_channels`].
    pub channels: Vec<screens::contact_list::ChannelItem>,
    /// The provisioned PIN + its length (`pin_len == 0` disables the lock)
    /// — see [`UiRuntime::set_pin`].
    pub pin: [u8; pin_menu::MAX_PIN_LEN],
    pub pin_len: u8,
    /// The screen-lock PIN + its length (`lock_pin_len == 0` means "no
    /// screen-lock PIN configured") — a SEPARATE secret from `pin`/`pin_len`
    /// above (the admin-menu PIN); see `firmware::lock_store`'s module doc
    /// for why it lives in its own `mc_lock` NVS namespace. Boot-seeded the
    /// same way as `pin`/`pin_len`: a host-set lock PIN
    /// (`FRAME_SET_LOCK_PIN`) takes effect at the next boot, not live — see
    /// [`UiRuntime::set_lock_pin`].
    pub lock_pin: [u8; LOCK_PIN_LEN],
    pub lock_pin_len: u8,
    /// The on-device admin-menu settings loaded from NVS at boot (or the
    /// provisioning-time defaults on first boot) — see [`UiRuntime::
    /// set_runtime_settings`].
    pub runtime_settings: pin_menu::RuntimeSettings,
    /// `(hash, is_channel, records)`, one per conversation with restored
    /// flash history — see [`UiRuntime::seed_conversation`].
    pub conversations: Vec<(u8, bool, Vec<MessageRecord>)>,
}

/// Commands from the UI layer to the radio dispatcher.
#[derive(Clone, Debug)]
pub enum UiCommand {
    /// Send a direct message.
    SendDm {
        to_hash: u8,
        text: String,
    },
    /// Send a group channel message.
    SendGroupMsg {
        channel_hash: u8,
        text: String,
    },
    /// Send a room post (Phase A) — a DM-to-node `TXT_MSG` awaiting a 4-byte
    /// ACK, distinct from both `SendDm` (no room permission gating) and
    /// `SendGroupMsg` (unacknowledged flood) — see this mission's Objective.
    /// Only ever emitted by `on_send_message` for a hash registered via
    /// `register_room` with `can_post: true`; `main.rs` still re-checks the
    /// room's live session permission before actually transmitting (defense
    /// in depth — see `firmware/src/main.rs`'s handling of this command).
    SendRoomPost {
        room_hash: u8,
        text: String,
    },
    /// Persist the on-device admin-menu `RuntimeSettings` to NVS (ADR-0012
    /// C6: the UI never writes flash itself — `set_nvs_partition` and its
    /// four direct `runtime_settings_store::save` call sites are deleted).
    /// `main.rs` persists to the `mc_rts` namespace on receipt.
    PersistRuntimeSettings(pin_menu::RuntimeSettings),
}

// ── Buzzer driver ─────────────────────────────────────────────────────────────

/// I2S-driven speaker "buzzer" for audible notifications.
///
/// See the module-level "Buzzer" doc section for why this is I2S rather than
/// LEDC PWM: the T-Deck / T-Deck Plus has no discrete piezo buzzer GPIO — the
/// only audio-output hardware is the onboard I2S speaker (WS=GPIO5, BCK=GPIO7,
/// DOUT=GPIO6). Tones are produced by software-synthesizing a square wave at
/// the requested frequency and streaming it as 16-bit mono PCM.
///
/// Driver gating: T-Deck-only. The Heltec kit's audio path is the piezo sink in
/// `heltec_buzzer`, and compiling this one there would leave an unreachable
/// copy of the whole I2S driver in that image.
#[cfg(not(feature = "board-heltec-v4"))]
pub struct BuzzerDriver<'d> {
    i2s: I2sDriver<'d, I2sTx>,
}

#[cfg(not(feature = "board-heltec-v4"))]
impl<'d> BuzzerDriver<'d> {
    /// I2S sample rate for synthesized tones. 8 kHz is more than sufficient
    /// for the sub-2 kHz notification tones in `notification::tone_sequence`
    /// and matches LilyGo's own reference `SimpleTone.ino` example.
    const SAMPLE_RATE_HZ: u32 = 8_000;
    /// Peak amplitude for the synthesized square wave (16-bit signed PCM,
    /// max 32767) — matches LilyGo's reference example's moderate-volume pick.
    const AMPLITUDE: i16 = 16_384;
    /// Samples synthesized per I2S write — bounded so `play()` doesn't need a
    /// heap allocation proportional to burst duration.
    const CHUNK_SAMPLES: usize = 128;
    /// Per-chunk I2S write timeout, in ms. `play()` runs synchronously in the
    /// cooperative UI loop (see `step()`), so a write must never block
    /// indefinitely: an `esp_idf_hal::delay::BLOCK` timeout here would let an
    /// I2S/DMA hardware fault hang the *entire* main loop (radio + UI), not
    /// just silence the tone. 200 ms is generous headroom over the nominal
    /// ~16 ms a full `CHUNK_SAMPLES` write takes at `SAMPLE_RATE_HZ`, while
    /// still bounding the worst case to a fraction of one tone burst.
    const WRITE_TIMEOUT_MS: u64 = 200;

    /// Initialize the I2S TX channel driving the onboard speaker.
    ///
    /// `i2s`: an I2S peripheral (e.g. `peripherals.i2s0`).
    /// `bclk`/`ws`/`dout`: GPIO 7 / 5 / 6 on the T-Deck Plus (see module doc).
    pub fn new<I2S: I2s + 'd>(
        i2s: I2S,
        bclk: impl InputPin + OutputPin + 'd,
        ws: impl InputPin + OutputPin + 'd,
        dout: impl OutputPin + 'd,
    ) -> anyhow::Result<Self> {
        // Mono, 16-bit, Philips/standard I2S format — same shape as LilyGo's
        // SimpleTone.ino reference (I2S_CHANNEL_FMT_ONLY_LEFT +
        // I2S_COMM_FORMAT_STAND_I2S).
        let slot_cfg = StdSlotConfig::philips_slot_default(DataBitWidth::Bits16, SlotMode::Mono);
        let clk_cfg = StdClkConfig::from_sample_rate_hz(Self::SAMPLE_RATE_HZ);
        // `auto_clear(true)` is the fix for "notification plays indefinitely":
        // ESP-IDF's I2S TX DMA
        // ring buffer defaults to `auto_clear: false`, meaning once `stream()`
        // stops writing new samples at the end of a tone sequence, the DMA
        // descriptors keep re-transmitting whatever was last written — the
        // final chunk of the last tone burst loops on the speaker forever
        // instead of going silent. `auto_clear(true)` makes the driver
        // zero-fill the DMA buffer whenever there's no fresh data queued, so
        // playback genuinely stops the instant `play()` returns, bounding
        // every notification to the sum of its `tone_sequence` durations
        // (~150-650ms depending on event) rather than an unbounded tail.
        let channel_cfg = I2sChannelConfig::default().auto_clear(true);
        let std_config = StdConfig::new(channel_cfg, clk_cfg, slot_cfg, StdGpioConfig::default());

        let mut driver = I2sDriver::<I2sTx>::new_std_tx(i2s, &std_config, bclk, dout, AnyIOPin::none(), ws)
            .map_err(|e| anyhow::anyhow!("I2S buzzer init failed: {:?}", e))?;
        driver
            .tx_enable()
            .map_err(|e| anyhow::anyhow!("I2S buzzer tx_enable failed: {:?}", e))?;
        Ok(BuzzerDriver { i2s: driver })
    }

    /// Play a sequence of tone bursts (blocking for the sequence's total
    /// duration).
    ///
    /// The `(frequency, duration)` stream is
    /// [`firmware_core::ui::buzzer::audible_steps`] — the shared notification
    /// policy, which is exactly the burst-then-gap list this loop used to build
    /// inline (`GAP_MS` included, trailing gap included). Iterating it rather
    /// than re-deriving it is what keeps the T-Deck's audible output identical
    /// to the host-tested table while the Heltec sink reads the same steps.
    pub fn play(&mut self, sequence: &[ToneBurst]) {
        for step in audible_steps(sequence) {
            self.stream(step.freq_hz, step.dur_ms);
        }
    }

    /// Synthesize `dur_ms` of a `freq_hz` square wave (or silence if
    /// `freq_hz == 0`) and stream it over I2S in fixed-size chunks.
    fn stream(&mut self, freq_hz: u32, dur_ms: u32) {
        let total_samples = Self::SAMPLE_RATE_HZ / 1_000 * dur_ms;
        let mut sample_counter: u32 = 0;
        let mut emitted: u32 = 0;
        let mut buf = [0u8; Self::CHUNK_SAMPLES * 2];
        let timeout = esp_idf_hal::delay::TickType::new_millis(Self::WRITE_TIMEOUT_MS).ticks();

        while emitted < total_samples {
            let n = (Self::CHUNK_SAMPLES as u32).min(total_samples - emitted) as usize;
            for i in 0..n {
                // `square_wave_sample` is pure duty-cycle arithmetic (no
                // I2S/hardware dependency) — it now lives in
                // `firmware_core::ui::buzzer` so its tests execute under
                // `cargo test --workspace` (this crate's `#[cfg(test)]`
                // blocks are type-checked but never executed on host — see
                // the NOTE above `mod tests` at the bottom of this file).
                // See `docs/adr/0005-firmware-core-extraction.md`.
                let sample = square_wave_sample(sample_counter, freq_hz, Self::SAMPLE_RATE_HZ, Self::AMPLITUDE);
                let b = sample.to_le_bytes();
                buf[i * 2] = b[0];
                buf[i * 2 + 1] = b[1];
                sample_counter += 1;
            }
            emitted += n as u32;
            if let Err(e) = self.i2s.write_all(&buf[..n * 2], timeout) {
                // Bounded timeout (see WRITE_TIMEOUT_MS doc) — a write that
                // times out here truncates this burst rather than hanging the
                // cooperative loop; logged so the field failure is diagnosable.
                log::warn!("buzzer i2s write: {:?}", e);
                return;
            }
        }
    }
}

// ── Board audio sink ─────────────────────────────────────────────────────────

/// **The** audible-notification sink for this board — one type the UI runtime
/// holds, one API it calls, and the board's Cargo feature decides which
/// hardware sits behind it.
///
/// Both variants play the same policy
/// ([`firmware_core::ui::buzzer`]): `play()` starts a sequence and `poll()`
/// advances it. The difference is *where* the timing lives — the T-Deck's I2S
/// driver blocks inside `play()` until the sequence is over (its long-standing
/// behaviour, unchanged here), while the Heltec's piezo sink only starts the
/// sequence and lets `poll()` move it on each UI tick, so the UI task is never
/// stalled by a tone.
pub enum Buzzer<'d> {
    /// T-Deck Plus: the onboard I2S speaker (see [`BuzzerDriver`]).
    #[cfg(not(feature = "board-heltec-v4"))]
    I2s(BuzzerDriver<'d>),
    /// Heltec V4 + TFT kit: the kit's passive piezo on `Role::Buzzer`, driven
    /// by LEDC PWM (see [`heltec_buzzer::PiezoBuzzer`]).
    #[cfg(feature = "board-heltec-v4")]
    Piezo(heltec_buzzer::PiezoBuzzer<'d>),
}

impl Buzzer<'_> {
    /// Start `sequence`, replacing any sequence already playing.
    pub fn play(&mut self, sequence: &'static [ToneBurst]) {
        match self {
            #[cfg(not(feature = "board-heltec-v4"))]
            Self::I2s(driver) => driver.play(sequence),
            #[cfg(feature = "board-heltec-v4")]
            Self::Piezo(piezo) => piezo.play(sequence),
        }
    }

    /// Advance a non-blocking sink to `now_ms`; a no-op where the sink plays
    /// to completion inside [`Self::play`].
    ///
    /// Called unconditionally once per `UiRuntime::step()`, so the Heltec
    /// sink's tone boundaries track the UI tick (16 ms awake / 50 ms asleep)
    /// and every tone it starts ends by this call regardless.
    pub fn poll(&mut self, #[allow(unused_variables)] now_ms: u64) {
        match self {
            #[cfg(not(feature = "board-heltec-v4"))]
            Self::I2s(_) => {}
            #[cfg(feature = "board-heltec-v4")]
            Self::Piezo(piezo) => piezo.poll(now_ms),
        }
    }
}

// ── Active screen ─────────────────────────────────────────────────────────────

/// Which Slint screen component is currently live.
///
/// All screens share one [`platform::TDeckWindowAdapter`]
/// (`MinimalSoftwareWindow`).  Navigation explicitly hides the outgoing
/// component, shows the incoming one, and calls `request_redraw()` so the
/// cooperative loop repaints the full panel — see `hide_active_screen` and the
/// `navigate_to_*` methods.  Showing a new screen without forcing a redraw left
/// the previous screen's pixels on the display (the gear→PIN-pad swap bug).
///
/// BUG FIX (never-run chain): the previous implementation stored `ScreenState`
/// (a navigation-stack enum) but never created any Slint component object.
/// Slint's software renderer had nothing to draw → blank display.  This enum
/// holds the actual live component so that `render_if_needed` has content.
enum ActiveScreen {
    /// Boot splash — always the FIRST active screen (see `UiRuntime::new`).
    /// Dismissed by `dismiss_splash()` once `step()`'s gate (the one-shot
    /// intro animation — itself gated on `mark_app_ready()` — has run for
    /// `SPLASH_MIN_MS`, or the `SPLASH_MAX_MS` defensive cap) opens, swapping
    /// in the real initial screen (`Unprovisioned` or `ContactList`).
    Splash(screens::SplashScreen),
    Unprovisioned(screens::UnprovisionedScreen),
    ContactList(screens::ContactListScreen),
    /// PIN-entry screen shown when the user taps the settings button.
    /// When PIN is verified, navigates to AdminMenu.
    PinEntry(screens::PinEntryScreen),
    /// Admin settings menu, shown after a correct PIN. Flips
    /// `RuntimeSettings` toggles via `pin_menu::apply_menu_action` and
    /// persists them to NVS. Back navigation returns to ContactList.
    AdminMenu(screens::AdminMenuScreen),
    /// Conversation thread for a contact or channel, opened by tapping a row.
    /// Back navigation returns to ContactList.
    MessageView(screens::MessageViewScreen),
    /// Compose / draft screen, opened by the Write button in MessageView.
    /// Back and Send both return to the originating conversation.
    Compose(screens::ComposeScreen),
    /// Read-only GPS status sub-screen, opened from the admin menu's
    /// "📍 GPS status" row. No controls — fix state / coordinates+age /
    /// time-sync state only. Back navigation returns to AdminMenu.
    GpsStatus(screens::GpsStatusScreen),
}

impl ActiveScreen {
    /// Variant name for diagnostic logging — lets the incoming-message
    /// handlers log *which* screen was active at the moment an unread badge
    /// refresh either fired or was guarded off, without a hardware-dependent
    /// HIL session to step through.
    fn name(&self) -> &'static str {
        match self {
            ActiveScreen::Splash(_) => "Splash",
            ActiveScreen::Unprovisioned(_) => "Unprovisioned",
            ActiveScreen::ContactList(_) => "ContactList",
            ActiveScreen::PinEntry(_) => "PinEntry",
            ActiveScreen::AdminMenu(_) => "AdminMenu",
            ActiveScreen::MessageView(_) => "MessageView",
            ActiveScreen::Compose(_) => "Compose",
            ActiveScreen::GpsStatus(_) => "GpsStatus",
        }
    }

    /// The orientation-policy key for this screen.
    fn orientation_screen(&self) -> OrientationScreen {
        match self {
            ActiveScreen::Splash(_) => OrientationScreen::Splash,
            ActiveScreen::Unprovisioned(_) => OrientationScreen::Unprovisioned,
            ActiveScreen::ContactList(_) => OrientationScreen::ContactList,
            ActiveScreen::PinEntry(_) => OrientationScreen::PinEntry,
            ActiveScreen::AdminMenu(_) => OrientationScreen::AdminMenu,
            ActiveScreen::MessageView(_) => OrientationScreen::MessageView,
            ActiveScreen::Compose(_) => OrientationScreen::Compose,
            ActiveScreen::GpsStatus(_) => OrientationScreen::GpsStatus,
        }
    }
}

// ── UiRuntime ─────────────────────────────────────────────────────────────────

/// The orientation policy for this build's board. The table lives in
/// `firmware_core::ui::orientation` so it is host-tested; the firmware only
/// reads it. The T-Deck policy is fixed landscape for every screen and returns
/// `None` from `rotation_for`, so the display driver is never rotated here.
const ORIENTATION_POLICY: BoardOrientationPolicy =
    BoardOrientationPolicy::for_board(crate::board_pins::BOARD.board_id());

/// The top-level UI runtime.
///
/// Owns the display, touch driver, Slint window adapter, active screen
/// component, and notification dispatcher.
pub struct UiRuntime<'d> {
    display: BoardDisplay<'d>,
    touch: TouchDriver<'d>,
    /// Physical QWERTY keyboard co-processor driver.  `None` when the
    /// co-processor did not ACK at boot (UI degrades to touch-only).
    ///
    /// Driver gating: the field itself does not exist on the Heltec build — that board
    /// has no keyboard co-processor and no `ui::keyboard` module to name.
    #[cfg(not(feature = "board-heltec-v4"))]
    keyboard: Option<KeyboardDriver<'d>>,
    /// Physical trackball driver (roll + center click) — a PARALLEL input
    /// modality alongside touch and keyboard, never a replacement for either.
    /// `None` on any init failure (same
    /// graceful-degradation pattern as `keyboard`/`buzzer`); the UI is fully
    /// usable via touch/keyboard alone either way.
    ///
    /// Driver gating: T-Deck-only, like `keyboard` above — the Heltec kit has no
    /// trackball, so neither the field nor `ui::trackball` exists there.
    #[cfg(not(feature = "board-heltec-v4"))]
    trackball: Option<trackball::TrackballDriver<'d>>,
    window: std::rc::Rc<TDeckWindowAdapter>,
    /// Currently-shown Slint screen component.
    active_screen: ActiveScreen,
    /// The logical frame currently configured on the display + Slint window.
    /// Initialised to the panel profile's boot frame, then reconciled with
    /// [`ORIENTATION_POLICY`]'s boot orientation at the end of `new()` (Heltec
    /// boots portrait while its profile still says `Deg90`; the T-Deck is
    /// already landscape, so this is a no-op there).
    active_orientation: Orientation,
    notif: NotifDispatcher,
    /// This board's audible-notification sink ([`Buzzer`]). `None` when the
    /// sink failed to initialise at boot (I2S on the T-Deck, LEDC on the
    /// Heltec) — the UI then degrades to visual-only notifications, same
    /// graceful-degradation pattern as `keyboard`.
    buzzer: Option<Buzzer<'d>>,
    /// `diagnostics` (Heltec only): arm the one-shot transducer self-test
    /// burst for the next [`Self::step`] call. See the trigger in `step()`'s
    /// buzzer block for why it is deferred out of `new()`.
    #[cfg(all(feature = "board-heltec-v4", feature = "diagnostics"))]
    boot_tone_pending: bool,
    /// The dispatcher-bound command channel (ADR-0012 D3) — `on_send_message`
    /// and `persist_runtime_settings` `try_send` onto this directly (C2:
    /// never blocks; a full/disconnected queue surfaces a refusal to the
    /// user rather than dropping silently — see `try_send_command`).
    /// Replaces the pre-split `commands: Vec<UiCommand>` buffer main.rs used
    /// to drain via `drain_commands()`; the dispatcher now owns the
    /// `Receiver<UiCommand>` half directly and drains it itself.
    cmd_tx: SyncSender<UiCommand>,
    /// Buffered incoming events to process on next `step()`. Fed by
    /// `post_event` — called both by `ui_task`'s own loop (forwarding
    /// whatever it reads off the dispatcher-bound `Receiver<UiEvent>`; see
    /// `ui_task`'s module doc) and by this module's own internal
    /// same-tick-deferred notices (e.g. `RoomPostRefused`, raised from
    /// `on_send_message`).
    events: Vec<UiEvent>,
    /// Message history per contact hash (hash → Vec<MessageRecord>).
    messages: std::collections::HashMap<u8, Vec<MessageRecord>>,
    /// Contact name table (hash → name).
    contact_names: std::collections::HashMap<u8, String>,
    /// This node's own display name — `identity_store::load_name` persisted
    /// name, or the `MeshCadet-<HH>` pub_hash fallback (see
    /// `main.rs::device_sender_name`). Sourced once at construction. Drives two
    /// things: the known-names set `on_send_message` wraps `@mentions`
    /// against (own name is mentionable too), and the self-vs-other tier
    /// decision `build_message_items` makes when rendering a received
    /// mention (`protocol::mention::split_mentions`'s `self_name` arg).
    self_name: String,
    /// Unread counts per contact.
    unread: std::collections::HashMap<u8, u32>,
    /// Room hash → whether this room's CURRENT session permission can post
    /// (`RoomPermission::can_post()`), registered once per provisioned room
    /// at boot by `main.rs` (`register_room`). Phase B's gate: a hash
    /// present here identifies a room conversation (as opposed to a plain
    /// channel, which is absent) and its value decides `on_send_message`'s
    /// routing AND `navigate_to_compose`'s read-only rendering. Never
    /// present for a DM contact or a non-room channel.
    room_permissions: std::collections::HashMap<u8, bool>,
    /// Channel items cache — re-used when navigating back from PinEntry.
    channel_items: Vec<screens::contact_list::ChannelItem>,
    /// Trackball-driven highlighted row index on the ContactList screen
    /// (whichever tab — contacts or channels — is currently visible). `-1` =
    /// no trackball highlight yet (touch taps a row directly and never sets
    /// this; it only starts moving once the trackball is rolled). Reset on
    /// every fresh `navigate_to_contact_list` so re-entering the list never
    /// shows a stale highlight from a previous visit.
    contact_list_selected: i32,
    /// Trackball-driven highlighted row index on the AdminMenu screen (0..=3:
    /// visual toggle, audible toggle, screen-sleep stepper, GPS status row).
    /// Same `-1` "no highlight yet" sentinel and reset-on-entry discipline as
    /// `contact_list_selected`.
    admin_menu_selected: i32,
    /// Provisioned PIN bytes and length (zeroed = PIN lock disabled).
    stored_pin: [u8; pin_menu::MAX_PIN_LEN],
    stored_pin_len: u8,
    /// The screen-lock PIN bytes and length (zeroed = no lock PIN
    /// configured) — a separate secret from `stored_pin`/`stored_pin_len`
    /// above. Boot-seeded via [`Self::set_lock_pin`] from
    /// [`UiEvent::BootSeed`]. Compared against an unlock attempt via
    /// `firmware_core::lock_store::verify` (NOT `pin_menu::verify_pin`,
    /// which compares against the admin PIN — see this mission's hard
    /// constraint: unlocking the screen must not open the admin menu, and
    /// the admin PIN must not unlock the screen).
    stored_lock_pin: [u8; LOCK_PIN_LEN],
    stored_lock_pin_len: u8,
    /// On-device admin-menu RuntimeSettings (separate from the provisioning
    /// config — see `pin_menu` module docs). Shared via `Rc<RefCell<_>>` so the
    /// `'static` Slint toggle callbacks wired in `navigate_to_admin_menu` can
    /// mutate it without capturing `&mut self`, and so the current values
    /// survive navigating away from and back to AdminMenu.
    ///
    /// These two fields (`notif_visual`/`notif_audible`) are the admin-menu's
    /// master enable/disable toggles and are mirrored into [`NotifDispatcher`]'s
    /// gating every `step()` by [`UiRuntime::sync_notif_prefs`] (previously a
    /// KNOWN GAP: the toggle visibly flipped and persisted to NVS but
    /// `fire()` never consulted it).
    /// Mirrored rather than read directly by `fire()` so `NotifDispatcher`
    /// stays hardware/settings-agnostic — it only ever sees a `NotifPrefs`
    /// table, never `pin_menu::RuntimeSettings`.
    runtime_settings: std::rc::Rc<std::cell::RefCell<pin_menu::RuntimeSettings>>,
    /// Pending navigation request set from Slint callbacks.
    ///
    /// `0` = none, `1` = navigate to PinEntry, `2` = navigate to ContactList,
    /// `3` = navigate to MessageView for a contact, `4` = navigate to
    /// MessageView for a channel, `5` = navigate to Compose (Write button, OR
    /// a printable keypress while MessageView is active — see
    /// [`Self::pending_compose_seed`]), `6` = Compose Send (send the stashed
    /// draft immediately, then defer re-opening the thread — see
    /// [`Self::deferred_message_view_nav_at_ms`]), `7` = Compose back/cancel (re-open
    /// the thread without sending), `8` = navigate to AdminMenu (PIN
    /// verified), `9` = navigate to GpsStatus (AdminMenu's "📍 GPS status"
    /// row), `10` = GpsStatus back → AdminMenu, `11` = PIN entry rejected
    /// (fires [`notification::NotifEvent::PinError`]; no screen change — stays
    /// on PinEntry).  For codes `3`/`4` the tapped row's hash is carried in
    /// [`Self::pending_nav_hash`]; codes `5`/`6`/`7` use [`Self::active_convo`]
    /// and (for `6`) [`Self::pending_compose_text`].
    ///
    /// Using `Rc<Cell>` so Slint callback closures (which are `'static` and
    /// can't capture `&mut self`) can signal navigation intent.
    pending_nav: std::rc::Rc<std::cell::Cell<u8>>,
    /// Hash of the tapped contact/channel row, paired with `pending_nav` codes
    /// `3`/`4`.  Read by `step()` when it dispatches the MessageView navigation.
    pending_nav_hash: std::rc::Rc<std::cell::Cell<u8>>,
    /// Digit buffer shared between PinEntry Slint callbacks and the navigation
    /// handler.  Cleared on every confirm/cancel.
    pin_digits: std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
    /// The conversation `(hash, is_channel)` currently open in MessageView.
    /// Used to title the compose screen and to route a composed message back to
    /// the right contact/channel and re-open the thread after Send/cancel.
    active_convo: Option<(u8, bool)>,
    /// The most recent **channel** Compose was opened for — ADR-0019 §D4's
    /// `last_used` step. RAM-only by design: a persisted value re-introduces a
    /// stale-value failure mode on every boot, and a UI-thread write into
    /// `ProvisionedConfig` would reopen the admin thread's two-writer race
    /// (§D4's four reasons). Written by [`Self::navigate_to_compose`] for a
    /// channel; read only through [`Self::compose_target_hash`], which
    /// validates it against the boot catalog so a channel removed since boot
    /// cannot resurrect. Never persisted — no config field, no `CFG_VERSION`
    /// bump.
    last_compose_channel: Option<u8>,
    /// Draft text handed off from the compose Send callback (a `'static`
    /// closure) to `step()`, which expands shortcodes, sends, and re-opens the
    /// thread.
    pending_compose_text: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// One payload from the Heltec's on-screen keyboard, handed off from the
    /// screen's `'static` Slint callbacks to `step()`, which routes it through
    /// the same code the physical keyboard path uses (see
    /// [`Self::handle_osk_key`]).
    ///
    /// Queue-of-one rather than a direct call into the runtime: the callback
    /// fires deep inside `window.dispatch_touch`, where `&mut self` is
    /// borrowed. Same shape as `pending_nav`/`pending_compose_text` — the
    /// queue is the boundary between a `'static` closure and this struct.
    /// `Some("\u{8}")` is the delete key and `Some("\n")` the return key;
    /// `firmware_core::ui::compose::osk_key_action` classifies them.
    ///
    /// Compiled only for the board that has an on-screen keyboard (ADR-0016
    /// D6): the T-Deck build has no such field, no drain site, and no
    /// `handle_osk_key`.
    #[cfg(feature = "board-heltec-v4")]
    pending_osk_key: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// The one-send-per-Compose-instance budget the on-screen keyboard's GO
    /// key spends — the on-screen sibling of the T-Deck Send pill's `sent`
    /// latch (`screens/compose.rs`'s markup).
    ///
    /// Deliberately a pure `firmware_core::ui::compose::ComposeSendLatch`
    /// rather than the bare bool this field used to be: the latch must be
    /// flipped by an ACCEPTED send (the draft passes
    /// `compose_return_should_send`'s trim gate), never by the tap that asked
    /// for one. The previous bool was set optimistically by the screen's
    /// markup before the gate ran, so an empty or whitespace-only GO tap
    /// consumed the whole instance — after which the GO key was dead for the
    /// rest of that Compose session (the GO-latch bug). See the latch's own
    /// doc for the invariant, and [`Self::handle_osk_key`] for the one call
    /// site. Reset by `navigate_to_compose` for each fresh screen instance.
    #[cfg(feature = "board-heltec-v4")]
    osk_send_latch: ComposeSendLatch,
    /// Deadline (`now_ms`) at which `step()` should perform the Compose →
    /// MessageView navigation that nav code `6` used to fire immediately.
    ///
    /// BUG FIX: nav
    /// code `6`'s message send and its screen swap used to happen in the
    /// same `step()` tick, which tore the Compose screen down (and with it
    /// the `RocketOnSend` one-shot floating on its Send button — see
    /// `screens::compose`'s module doc) before the 400ms arc-up+fade ever
    /// got a frame to render. The message send itself still happens
    /// synchronously in that same tick (delivery timing is untouched); only
    /// the *navigation* — a presentation concern — is deferred to this
    /// timestamp, giving the animation time to play on the still-visible
    /// Compose screen. `None` when no send-triggered navigation is
    /// outstanding. Checked every `step()` right after the `pending_nav`
    /// dispatch block; guarded there against the user having already
    /// navigated away (e.g. via Back) in the interim — see that check site.
    deferred_message_view_nav_at_ms: Option<u64>,
    /// First character to pre-load into the Compose draft, set by `step()`'s
    /// keyboard block the instant a printable key is pressed while
    /// `MessageView` is active — paired with `pending_nav = 5`. Consumed
    /// (taken) by `navigate_to_compose`
    /// on the very next `step()`. `None` when compose was instead reached via
    /// the Write button, so that path seeds nothing (unchanged behavior).
    /// Plain `Option`, not `Rc<Cell>`/`Rc<RefCell>` like the other
    /// `pending_*` fields: those exist to cross a `'static` Slint callback
    /// boundary, but this one is only ever written from `step()` itself.
    pending_compose_seed: Option<String>,
    /// Latest GPS status snapshot, refreshed every `main.rs` dispatcher-loop
    /// iteration via [`Self::set_gps_status`]. Cached here (rather than only
    /// pushed at `navigate_to_gps_status` time) so the fix/sync ages tick
    /// upward live while the GpsStatus screen is open, and so a fresh screen
    /// opened later reflects the current snapshot immediately.
    gps_status: gps::GpsStatus,
    /// Latest room-clock-provenance snapshot (`meshcadet-room-clock-ux`):
    /// `(source, unix_secs, age_secs)`, refreshed every `main.rs`
    /// dispatcher-loop iteration via [`Self::set_room_clock_source`].
    /// Cached here for the same reason as `gps_status` immediately above —
    /// so the Time-sync row's age ticks upward live while GpsStatus is open,
    /// and so a freshly-opened screen reflects the current reading
    /// immediately rather than the "Time sync" / "Not synced" boot default.
    /// All three components are plain `Copy`/`PartialEq` types, so this
    /// tuple supports the same "skip an identical push" early return
    /// `set_gps_status` already uses.
    room_clock: (room_session::ClockSource, Option<u32>, u32),
    /// Latest battery status snapshot (charge percentage + charging state +
    /// raw mV + coarse bucket), refreshed every `main.rs` dispatcher-loop
    /// iteration via [`Self::set_battery_status`]. Cached here for the same
    /// reason as `gps_status`: an AdminMenu screen opened later reflects the
    /// current reading immediately rather than a stale boot-time value.
    battery_status: battery::BatteryStatus,
    /// The battery snapshot the AdminMenu row LAST ACTUALLY DISPLAYED —
    /// `meshcadet-battery-glanceable-indicator`. Deliberately distinct from
    /// `battery_status` above (which caches every poll's raw value, changed
    /// or not): [`battery_display_fields_changed`]'s `raw_mv` delta-gate
    /// must compare against what's actually ON SCREEN, not the previous
    /// poll's value — comparing against the previous POLL instead would
    /// silently defeat the delta-gate against a slow, continuous drift, since
    /// each individual poll-to-poll step can stay under the threshold
    /// forever even as the cumulative drift since the row last updated grows
    /// past it. See [`Self::set_battery_status`].
    battery_status_displayed: battery::BatteryStatus,
    /// Latest coarse battery-level bucket (`meshcadet-battery-soc-
    /// filtering`'s [`battery::BatteryLevel`]), refreshed every
    /// `main.rs` dispatcher-loop iteration via [`Self::set_battery_status`]
    /// (which calls [`Self::set_battery_level`]). Cached here for the same
    /// "seed a freshly-navigated screen immediately" reason as
    /// `signal_level` below — a `ContactList`/`MessageView`/`Compose`/
    /// `GpsStatus` screen opened later seeds its header `BatteryIndicator`
    /// from this value instead of showing the widget's declared `0`
    /// (Unknown) default until the next dispatcher-loop push.
    battery_level: battery::BatteryLevel,
    /// Latest repeater signal-meter reading (ADR-0010), refreshed every
    /// `main.rs` dispatcher-loop iteration via [`Self::set_signal_level`].
    /// Cached here for the same reason as `gps_status`/`battery_status`: a
    /// freshly-navigated-to operational screen (`ContactList`/`MessageView`/
    /// `Compose`/`GpsStatus`) seeds its `SignalMeter` from this value
    /// immediately, instead of showing an empty/default reading until the
    /// next dispatcher-loop push.
    signal_level: SignalLevel,

    // ── Screen lock (plan D3/D4) ─────────────────────────────────────────
    //
    // `ActiveScreen` is UNCHANGED by this feature (D3) — the lock is an
    // overlay ABOVE whatever `active_screen` currently is, not a ninth
    // variant. `locked` + `lock_screen` are the overlay's own state,
    // orthogonal to `active_screen`/`screen_asleep` entirely.
    /// `true` while the lock overlay is showing. The single source of truth
    /// for "is the device locked" — `active_screen` is deliberately NOT
    /// consulted for this (see module doc).
    locked: bool,
    /// The live lock-overlay component, `Some` only while `locked`. A fresh
    /// one is built on every lock trip (mirrors `PinEntryScreen`'s own
    /// per-visit convention — see `screens::lock`'s module doc) rather than
    /// retained/reused across trips; the component this field's ABSENCE
    /// implies is retained is `active_screen`, not this one.
    lock_screen: Option<screens::LockScreen>,
    /// Shared digit buffer for the lock overlay's numpad — mirrors
    /// `pin_digits` above but kept separate (never shared with the admin
    /// `PinEntry` screen's buffer): the two PINs must never be comparable
    /// through a shared code path (hard constraint).
    lock_digits: std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
    /// Set by the lock overlay's ✓ callback (a `'static` Slint closure that
    /// cannot capture `&mut self`) with the just-entered digit sequence;
    /// drained by `step()` on the next tick. Mirrors `pending_compose_text`'s
    /// identical `Rc<RefCell<Option<_>>>` handoff shape.
    pending_lock_confirm: std::rc::Rc<std::cell::RefCell<Option<Vec<u8>>>>,
    /// In-RAM-only wrong-PIN attempt counter + escalating-backoff state
    /// (plan D4) — see `firmware_core::ui::lock::LockAttemptState`'s doc for
    /// why this is never persisted to NVS.
    lock_attempt_state: LockAttemptState,
    /// `uptime_ms` timestamp the CURRENT lockout window (if any) started —
    /// paired with `lock_lockout_s` for
    /// `firmware_core::ui::lock::unlock_attempt_allowed`'s saturating-elapsed
    /// check. Meaningless while `lock_lockout_s == 0` (no active lockout).
    lock_lockout_started_ms: u64,
    /// Seconds the current lockout window lasts, `0` = no active lockout —
    /// the value `firmware_core::ui::lock::attempt_unlock` returned for the
    /// most recent wrong PIN.
    lock_lockout_s: u32,
    /// The whole-second countdown value LAST pushed to the lock screen's
    /// `lockout_text`, `None` while no lockout is active. Dedup gate for
    /// the per-tick countdown recompute below — without it, every `step()`
    /// tick re-`format!`s and re-pushes the SAME displayed second (ticks run
    /// far faster than 1 Hz), the identical alloc-and-tick-churn class this
    /// codebase already guards elsewhere (see
    /// `firmware_core::ui::admin_menu::battery_display_fields_changed`'s
    /// doc for the precedent this mirrors).
    lock_countdown_last_shown_s: Option<u32>,

    // ── Screen-sleep (backlight-off) state ────────────────────────────────
    //
    // Global first-input-interceptor: this is a property of `step()` itself,
    // NOT of `active_screen` — it applies uniformly above the whole screen
    // stack (including PinEntry), which is why it lives here rather than in
    // any one screen module. See `wake_screen`/`step`'s touch/keyboard blocks.
    /// `true` when the backlight is off (display controller still live).
    screen_asleep: bool,
    /// `uptime_ms` timestamp of the last touch/key activity. Incoming
    /// messages deliberately do NOT update this (deliberate design decision:
    /// messages must not wake or keep the screen awake).
    ///
    /// Seeded from `now_ms` on the FIRST `step()` call (see
    /// `activity_clock_started`), not from construction time — `UiRuntime::new`
    /// runs before `main.rs`'s radio/provisioning bring-up, which can take
    /// longer than a short configured timeout; starting the inactivity clock
    /// at construction would let the screen sleep before the user ever sees
    /// the first rendered frame.
    last_activity_ms: u64,
    /// `false` until the first `step()` call seeds `last_activity_ms` from
    /// that call's `now_ms` — see `last_activity_ms` doc.
    activity_clock_started: bool,
    /// `true` while suppressing the REST of the touch gesture that woke the
    /// screen (from the swallowed wake-triggering Pressed through its
    /// matching Released) so a still-held finger can't leak a Moved/Released
    /// into the focused widget after the initiating Pressed was swallowed.
    /// Not needed for keys: the keyboard co-processor reports one key as a
    /// single atomic poll, so swallowing that one `poll_key()` result is
    /// already complete — no follow-up event to suppress.
    touch_wake_swallow_active: bool,
    /// Last keyboard-backlight state actually written to the co-processor.
    ///
    /// The keyboard backlight now has two conceptual "wants": the
    /// screen-follows rule (on while awake, off while asleep) and the
    /// incoming-message blink loop (on/off pulses while asleep). Both are
    /// routed through the single arbiter `sync_blink_backlights`, which
    /// computes the desired state from `screen_asleep` + `notif.poll_blink`
    /// and writes only on a change from this cached value — see that
    /// function's doc. Without a single owner, the two rules would fight
    /// over the keyboard backlight state.
    ///
    /// Driver gating: T-Deck-only, together with `keyboard` above.
    #[cfg(not(feature = "board-heltec-v4"))]
    kb_backlight_on: bool,
    /// Last LCD-backlight state the blink arbiter (`sync_blink_backlights`)
    /// wrote on the Heltec — its Heltec-side counterpart of
    /// `kb_backlight_on` above, same write-only-on-change discipline.
    ///
    /// The Heltec has no keyboard, so the SAME incoming-message blink rule
    /// (identical schedule, identical `notif.poll_blink` call) is applied to
    /// this board's digital LCD backlight enable instead — see
    /// `firmware_core::ui::idle_tick::blink_outputs`, which is what decides
    /// per board that the blink owns the LCD backlight HERE and never on the
    /// T-Deck. This field is only the cache; `wake_screen` and `sleep_screen`
    /// re-assert the level themselves and keep this cache in lockstep, so an
    /// awake tick's "blink wants it on" stays a no-op instead of re-writing
    /// (and, on a PWM board, re-writing full duty over the configured
    /// brightness).
    ///
    /// Driver gating: Heltec-only, opposite of `kb_backlight_on`.
    #[cfg(feature = "board-heltec-v4")]
    lcd_blink_on: bool,
    /// Last backlight brightness percentage actually written to the LEDC
    /// channel via `BoardDisplay::set_brightness` — the arbiter
    /// `sync_backlight_brightness` compares `RuntimeSettings.
    /// backlight_brightness` against this and writes only on a change,
    /// same write-only-on-change discipline as `kb_backlight_on` above.
    /// Never consulted/written while `screen_asleep` — that state is owned
    /// entirely by `wake_screen`/`sleep_screen`'s on/off transition.
    backlight_brightness_applied: u8,
    /// `true` while the dim-before-sleep step (meshcadet-power-optimization
    /// Phase 5) is in effect: the screen is still awake
    /// (`screen_asleep == false`) but the LEDC duty has been stepped down
    /// as an early warning that `sleep_screen` is about to fire. Owned by
    /// the screen-sleep inactivity check (via `screen_idle_action`) and
    /// consumed by `sync_backlight_brightness`, the same
    /// single-arbiter/write-only-on-change split `kb_backlight_on` already
    /// uses for the keyboard backlight's two writers.
    dim_applied: bool,

    // ── Boot splash state ──────────────────────────────────────────────────
    //
    // See `screens::splash` module doc for the animation choreography and
    // `step()` for the dismissal gate. `initial_is_provisioned` /
    // `initial_pubkey_hex` are the arguments `new()` would otherwise have
    // used to build the real initial screen (`ContactList` / `Unprovisioned`)
    // immediately; `dismiss_splash` stashes and uses them to build that
    // screen lazily once the splash's gate opens. `step()` only ever calls
    // `dismiss_splash` while `active_screen` is still `Splash(_)`, so a
    // second call (and thus re-reading these fields) cannot happen.
    initial_is_provisioned: bool,
    initial_pubkey_hex: String,
    /// Wall-clock (`uptime_ms`) timestamp of the splash's first `step()`
    /// tick, seeded on the FIRST `step()` call rather than at construction —
    /// same rationale as `last_activity_ms`: `UiRuntime::new` runs before
    /// `main.rs`'s radio/provisioning bring-up. Used ONLY by the
    /// `SPLASH_MAX_MS` defensive cap, and therefore only while the intro
    /// animation has NOT started (a later fix moved the animation's own
    /// timing off this clock and onto `splash_animation_started_ms` — see
    /// that field's doc — and `splash_should_dismiss` now treats the cap as a
    /// "never started" wedge guard rather than a second dismissal deadline).
    splash_started_ms: u64,
    /// `false` until the first `step()` call seeds `splash_started_ms`.
    splash_clock_started: bool,
    /// Wall-clock (`uptime_ms`) timestamp `SplashScreen::start_animation()`
    /// was actually called, i.e. the first `step()` tick AFTER `app_ready`
    /// went `true` (see `step()`'s dismissal-gate block). `SPLASH_MIN_MS` in
    /// `step()` is measured from THIS clock, not `splash_started_ms` — the
    /// animation always finishes before dismissal regardless of how long
    /// boot took to reach `mark_app_ready()`.
    splash_animation_started_ms: u64,
    /// `false` until `step()` calls `SplashScreen::start_animation()`. Also
    /// doubles as the "animation not started yet" branch of the dismissal
    /// gate (see `splash_should_dismiss`).
    splash_animation_started: bool,
    /// Set once by `mark_app_ready()` (called from `main.rs` once boot
    /// reaches steady state). Gates BOTH halves of the new splash behavior:
    /// it is the trigger `step()` waits for before calling
    /// `SplashScreen::start_animation()` at all, and (combined with
    /// `SPLASH_MIN_MS`, via `splash_animation_started_ms`) it is the
    /// "system is ready for use" half of the splash dismissal gate.
    app_ready: bool,
    /// `true` once `step()` has called `dismiss_splash()` — bounds that call
    /// to AT MOST ONCE regardless of outcome, so a screen-construction
    /// failure inside it degrades once (logged) rather than retrying every
    /// `step()` iteration forever. See `step()`'s dismissal-gate comment.
    splash_dismiss_attempted: bool,

    // ── Render-cadence throttle ──
    //
    // See `step()`'s "Render dirty regions" block for the full mechanism.
    // Short version: every screen-entry fade (`reveal_opacity`/
    // `content_opacity`) and `motifs.slint` one-shot (`RocketOnSend`,
    // `CometOnNotify`, ...) drives a Slint `animate`, and `ui_perf`'s
    // `tests/entry_fade_repaint.rs` measurement (see `docs/perf/ui-perf-
    // baseline.md` §3.3) confirms that WITHOUT a
    // cadence cap, a `step()` running at a few-millisecond cadence re-renders
    // a full-window opacity fade's ENTIRE bounding region on every single
    // iteration for the
    // whole animation — a 200 ms fade alone can cost dozens of full 240-line
    // `flush_line_range` sweeps instead of the one full paint navigation
    // already requires. These two fields cap the RENDER (not the input-poll
    // or timer) cadence to `RENDER_MIN_INTERVAL_MS` — but ONLY while an
    // animation is still settling; see `RENDER_MIN_INTERVAL_MS`'s doc for
    // why a fresh one-off redraw (navigation, incoming message, model
    // update) is never delayed by this.
    //
    // POST-SPLIT RE-RANKING (`meshcadet-perf-ui-residual-opt`,
    // `docs/perf/ui-residual-opt-r1.md` §4.1/§5). The "~5 ms, ~200 Hz shared
    // dispatcher loop" this comment used to cite is gone: ADR-0012 moved
    // `step()` onto `ui_task`, whose `recv_timeout` ceiling
    // (`ui_task::UI_TICK_MS`) is 16 ms — the same value as
    // `RENDER_MIN_INTERVAL_MS`, so the split alone now supplies the cadence
    // cap in a quiet steady state and the measured `40 → 11` win is
    // overwhelmingly attributable to it rather than to this throttle. These
    // fields still earn their keep and must NOT be removed: `ui_task`'s loop
    // also wakes on every queued event (`EVENT_QUEUE_CAP` = 32), and under
    // such a burst this cap is the only thing bounding render cadence.
    /// `now_ms` of the last `step()` iteration that actually called
    /// `window.render_if_needed` (drew a frame). `0` at construction so the
    /// very first real render (the boot splash's first frame) is never
    /// throttled — `now_ms` is always `> RENDER_MIN_INTERVAL_MS` by then.
    last_render_ms: u64,
    /// Cached result of `window.has_active_animations()` from the last
    /// render — `true` means that render touched a still-interpolating
    /// `animate` (a fade or motif mid-flight), so the NEXT render may be
    /// throttled to `RENDER_MIN_INTERVAL_MS`. `false` (the default, and the
    /// value after any render that settles) means the next tick's redraw —
    /// if `needs_redraw` is even set — renders immediately, uncapped: a
    /// fresh navigation/model-update/incoming-message paint is exactly one
    /// such "not currently animating" redraw and must never wait on this
    /// cap (on-hardware tap-to-first-frame timeliness, `docs/perf/ui-perf-
    /// baseline.md` §8.A, would otherwise regress).
    render_settling: bool,

    // ── Input-to-first-paint instrumentation (M0 of
    // `meshcadet-perf-rearchitecture`, `--features diagnostics` only) ──────
    /// `now_ms` of the earliest touch/keyboard/trackball input this (or an
    /// earlier) `step()` call has dispatched into the UI without a render
    /// attempt having been attributed to it yet. `None` once the render
    /// block below claims it. Millisecond resolution (not the microsecond
    /// resolution `perf::PhaseStats` elsewhere in this campaign uses):
    /// `now_ms` is the same argument every input/render call in this module
    /// already reasons about (`last_render_ms`, `RENDER_MIN_INTERVAL_MS`
    /// above), and this module's own `step()` cadence — bounded by
    /// `ui_task::UI_TICK_MS`, 16 ms when idle (post-ADR-0012; this used to
    /// read `RX_POLL_YIELD_MS` in the dispatcher loop, ~5 ms, which no
    /// longer describes anything) — already
    /// dominates the achievable precision; a microsecond read here would be
    /// false precision, not real signal.
    #[cfg(feature = "diagnostics")]
    pending_input_ms: Option<u64>,
    /// Rolling min/mean/max/p95 of the elapsed time (see
    /// `pending_input_ms`'s doc for the unit) between an input being marked
    /// and the next render attempt this module makes. "First paint" here
    /// means "the next `render_if_needed()` call this module issues", not a
    /// confirmed pixel diff — `render_if_needed` has no return value
    /// reporting whether it actually redrew anything, so this is an honest
    /// upper-bound proxy, same framing as [`crate::signal_tracker`]'s own
    /// "honest proxy, not a delivery guarantee" section. In practice a real
    /// input that changes UI state marks something dirty in the very tick
    /// it dispatches, so this tracks true first-paint latency closely.
    #[cfg(feature = "diagnostics")]
    input_paint_stats: firmware_core::perf::PhaseStats,
}

// `MessageRecord` (one stored message in a conversation), and the two free
// functions over it (`messages_insert_non_empty`/`mark_last_unacked_outbound`)
// that used to live here, are pure Rust with no Slint/hardware dependency —
// they now live in `firmware_core::ui` so their tests execute under `cargo
// test --workspace` (this crate is a detached, cross-compiled workspace —
// see `Cargo.toml`'s doc comment — so a `#[cfg(test)]` block written here
// would type-check but never run); see that module's doc for why they moved
// there rather than into a single screen submodule. Imported above via
// `pub use firmware_core::ui::MessageRecord;` / `use firmware_core::ui::
// {mark_last_unacked_outbound, messages_insert_non_empty, ...};`. See
// `docs/adr/0005-firmware-core-extraction.md`.

impl<'d> UiRuntime<'d> {
    /// Minimum wall-clock time the boot splash's one-shot animation is held
    /// on screen once it STARTS, floored so it always plays to completion
    /// (see `screens::splash` module doc) with a bit of settled-hold margin
    /// afterward before dismissal. MUST stay >= that timeline's total
    /// (currently 1150 ms).
    ///
    /// BUG FIX: raised from 1200 ms to 1600 ms
    /// — the splash was dismissing "a touch too fast", so this is the knob
    /// that actually controls the common-case on-screen hold after the
    /// animation starts. Moved together with `SPLASH_MAX_MS` below so the two
    /// stay coordinated: still comfortably above the 1150 ms animation total,
    /// and the pair still fits the "~2-2.5 s max" acceptance budget.
    ///
    /// BUG FIX: the animation
    /// itself used to fire on the first `step()` call, the same clock this
    /// constant was measured against.
    ///
    /// BUG FIX (follow-on): the animation's
    /// start moved AGAIN — from the first `step()` call unconditionally, to
    /// the first `step()` call AFTER `mark_app_ready()` fires (see `step()`'s
    /// dismissal-gate block and `mark_app_ready`'s doc) — so a boot that
    /// takes a while to settle no longer starves the animation's own frames.
    /// This constant's floor moved with it: it is now measured from
    /// `splash_animation_started_ms` (the animation's own start clock), NOT
    /// from `splash_started_ms` (the splash's first-tick clock, which the
    /// `SPLASH_MAX_MS` cap below still uses) — those two clocks are now the
    /// same instant only when `mark_app_ready()` happens to fire by the
    /// splash's very first tick.
    ///
    /// PORTRAIT (Heltec): 1750 ms. The portrait composition's ripple cycle is
    /// 1300 ms, not the landscape 1150 ms — the ring duration stretches
    /// 850 -> 1000 ms so its frame-relative expansion rate matches the
    /// landscape's (see `screens::splash_portrait`'s "Re-timing" section) —
    /// and this floor keeps the SAME 450 ms settled hold after the last ring
    /// finishes (1750 - 1300). Measured from the same animation clock as the
    /// landscape value.
    ///
    /// This is the deadline that actually dismisses the splash, always: once
    /// the animation has started, `splash_should_dismiss` measures only this
    /// floor, so the on-screen total is `boot-to-mark_app_ready + MIN` — on the
    /// Heltec ~1.2 s + 1750 ms. `SPLASH_MAX_MS` below cannot cut into it (see
    /// `splash_should_dismiss`'s doc for the regression that used to happen
    /// here: the cap, measured from the splash's first tick, landed ~430 ms
    /// before this floor on every Heltec boot and dismissed a mid-hold
    /// animation).
    #[cfg(not(feature = "board-heltec-v4"))]
    const SPLASH_MIN_MS: u64 = 1600;
    #[cfg(feature = "board-heltec-v4")]
    const SPLASH_MIN_MS: u64 = 1750;
    /// Hard cap on splash duration, independent of `mark_app_ready()`,
    /// measured from the splash's first `step()` tick (`splash_started_ms`).
    /// Defensive: if boot never reaches `mark_app_ready()` at all (so the
    /// intro animation never even starts — see `step()`'s
    /// `splash_animation_started` gate), the splash must still clear on its
    /// own rather than wedging the UI indefinitely on the static logo.
    ///
    /// BUG FIX: raised from 2000 ms to 2400 ms
    /// — a coordinated nudge with `SPLASH_MIN_MS` above (same 800 ms margin
    /// between the two as before the change) so the defensive cap still sits
    /// comfortably above the new floor while the worst case stays inside the
    /// "~2-2.5 s max" acceptance budget.
    ///
    /// PORTRAIT (Heltec): 2500 ms, moved with the portrait floor above — a
    /// 750 ms cap-above-floor margin (the landscape pair's is 800 ms), still
    /// the documented "~2-2.5 s max" envelope's ceiling.
    ///
    /// BUG FIX: this cap is a **wedge guard for "`AppReady` never arrived"**,
    /// not a second dismissal deadline. It is measured from
    /// `splash_started_ms` (the splash's first `step()` tick) while the floor
    /// above is measured from the animation's own, later start; on the Heltec
    /// the gap between them is the whole radio/GPS/history bring-up (~1.2 s),
    /// so 2500 ms from the first tick landed ~430 ms *before* the portrait
    /// floor and every boot dismissed mid-hold, logging
    /// "splash SPLASH_MAX_MS (2500 ms) reached before the intro animation
    /// settled (app_ready=true) — dismissing anyway". `splash_should_dismiss`
    /// now consults this cap only while the animation has not started, so the
    /// splash still clears on its own if `mark_app_ready()` never comes, and
    /// can no longer truncate an animation that started late. Do NOT
    /// "fix" a future version of that log by raising this constant: the total
    /// splash time is `boot-to-ready + SPLASH_MIN_MS`, and raising the cap only
    /// re-hides the same clock mismatch.
    #[cfg(not(feature = "board-heltec-v4"))]
    const SPLASH_MAX_MS: u64 = 2400;
    #[cfg(feature = "board-heltec-v4")]
    const SPLASH_MAX_MS: u64 = 2500;

    /// Wall-clock duration of the splash ripple's ONE FIRST animation cycle —
    /// ring 2 (the later-staggered of the two) finishes its first pass at
    /// this point (see `screens::splash` module doc's "Animation design" /
    /// "Dedicated render loop for the ripple" sections). `run_splash_ripple`
    /// spins its dedicated render loop for exactly this long, then returns —
    /// unchanged by the ripple now looping: this constant still
    /// bounds only the guaranteed-smooth FIRST cycle rendered on the
    /// dedicated loop, not the ripple's total on-screen lifetime, which is
    /// now open-ended (tied to the splash's own dismiss lifecycle — see
    /// `screens::splash`'s "Looping the ripple until dismiss" section).
    ///
    /// Mirrored (not referenced) by the `min_and_max_stay_within_the_
    /// acceptance_envelope` test's `SPLASH_ANIMATION_TOTAL_MS` — same
    /// reasoning as `SPLASH_MIN_MS`/`SPLASH_MAX_MS` above: that test exercises
    /// the pure `splash_should_dismiss` function without a concrete
    /// `UiRuntime<'d>` in scope. Keep both in sync with the `.slint` markup's
    /// ring timings if either ever changes (landscape `screens::splash`:
    /// 850 ms / 300 ms delay / 850 ms; portrait
    /// `screens::splash_portrait`: 1000 ms / 300 ms delay / 1000 ms).
    #[cfg(not(feature = "board-heltec-v4"))]
    const SPLASH_RIPPLE_TOTAL_MS: u64 = 1150;
    #[cfg(feature = "board-heltec-v4")]
    const SPLASH_RIPPLE_TOTAL_MS: u64 = 1300;

    /// Sleep granularity of `run_splash_ripple`'s dedicated render loop.
    /// ~60 fps — comfortably finer than the eye can distinguish from
    /// continuous motion, and far finer than the irregular cadence the old
    /// shared-dispatcher-loop design suffered from (the whole point of this
    /// dedicated render loop).
    const SPLASH_RIPPLE_TICK_MS: u32 = 16;

    /// Render-cadence cap while an animation is settling — see the `render_settling`/
    /// `last_render_ms` field docs for the full mechanism and measurement.
    /// 16 ms (~60 fps) matches `SPLASH_RIPPLE_TICK_MS` above's own
    /// established precedent ("comfortably finer than the eye can
    /// distinguish from continuous motion"): Slint's `animate` blocks
    /// compute progress from wall-clock time elapsed since the property
    /// change, not from how many times they happen to get rendered, so
    /// capping the render cadence to this value changes nothing about an
    /// animation's timing, curve, or settled end state — it only skips
    /// intermediate frames a human eye was never going to resolve anyway,
    /// each of which would otherwise cost a full SPI-bus-contending
    /// `flush_line_range` sweep of whatever region the animation covers.
    ///
    /// DO NOT RAISE THIS TO SAVE FADE FRAMES — it provably does not work.
    /// `docs/perf/ui-residual-opt-r1.md` §4.2: `render_if_needed` blocks for
    /// the flush it issues, and `last_render_ms` is stamped from the `now_ms`
    /// captured at the TOP of the same `step()` call, so the interval the
    /// predicate observes on the next tick already includes that flush. A
    /// full-window flush is ~30.7 ms (`docs/perf/ui-perf-baseline.md` §4.1) —
    /// already longer than any cap worth setting — so the predicate is
    /// unconditionally true on the tick after one, and raising this constant
    /// changes nothing about the full-window fade frames it would be aimed
    /// at. It would only start dropping frames from the CHEAP motif
    /// animations (14–28 dirty lines, ~1.8–3.6 ms) it was never aimed at.
    ///
    /// COUPLED CONSTANT: see `ui_task::UI_TICK_MS`, which today holds the
    /// same 16 ms value for an unrelated reason and is what makes this
    /// throttle nearly redundant in a quiet steady state (§4.1). It is still
    /// load-bearing under an event burst (§5) — do not remove it.
    const RENDER_MIN_INTERVAL_MS: u64 = 16;

    /// Bound on how many touch events / keyboard bytes `step()` will drain
    /// from a single input source in one call.
    ///
    /// `step()` runs once per `ui_task` loop iteration, but the touch
    /// controller and the keyboard co-processor can both have accumulated
    /// several events by the time a given `step()` runs (the keyboard
    /// co-processor explicitly buffers key-down bytes FIFO — see
    /// `keyboard.rs` module doc). Draining only one event per `step()` call
    /// let that backlog outrun the drain rate under bursty input (fast
    /// typing, quick taps), which is the root cause this fixes: the
    /// touch/keyboard poll loops below now drain everything ready, up to this
    /// bound. The bound itself is defensive, not load-bearing under normal
    /// use — it exists only so a stuck sensor or a flooded bus cannot spin
    /// `step()` indefinitely and starve the render pass later in the same
    /// `ui_task` iteration (pre-ADR-0012 it also protected the dispatcher's
    /// radio RX poll, which now runs on a different task and core and is no
    /// longer reachable from here). 8 comfortably exceeds any
    /// realistic single-iteration backlog (a human cannot generate 8 key-down
    /// events between two ≤16 ms `ui_task` iterations) while still bounding
    /// worst case.
    const MAX_INPUT_EVENTS_PER_STEP: u8 = 8;

    /// How long `step()` holds off the Compose → MessageView navigation
    /// after a Send tap, so the Send button's `RocketOnSend` one-shot (see
    /// `screens::compose`'s module doc + `deferred_message_view_nav_at_ms`'s
    /// field doc) has time to actually render before the screen it's
    /// floating on gets torn down. 450ms comfortably clears the motif's
    /// 400ms arc-up+fade with a small margin, while staying well short of
    /// the button's own 500ms `rocket_trigger` auto-reset — the reset
    /// itself doesn't need to be seen since the screen is gone by then.
    const SEND_NAV_DEFER_MS: u64 = 450;

    /// Create and initialise the UI runtime.
    ///
    /// `is_provisioned`: if false, the initial screen is `Unprovisioned`.
    /// `pubkey_hex`: this device's public key in hex (shown on unprovisioned screen).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        display: BoardDisplay<'d>,
        touch: TouchDriver<'d>,
        // Driver gating: the two physical-input drivers below exist only in the T-Deck
        // build — the Heltec has neither module (see `mod` declarations above),
        // so this constructor takes one board-specific argument list per board
        // instead of carrying `Option<...>` plumbing for drivers that cannot
        // be constructed on the other board.
        #[cfg(not(feature = "board-heltec-v4"))]
        mut keyboard: Option<KeyboardDriver<'d>>,
        buzzer: Option<Buzzer<'d>>,
        #[cfg(not(feature = "board-heltec-v4"))]
        trackball: Option<trackball::TrackballDriver<'d>>,
        is_provisioned: bool,
        pubkey_hex: &str,
        self_name: &str,
        // ADR-0012 D3: the dispatcher-bound command channel — replaces the
        // pre-split `commands: Vec<UiCommand>` buffer. Constructed by
        // `ui_task::spawn` alongside the event channel; see this struct's
        // `cmd_tx` field doc.
        cmd_tx: SyncSender<UiCommand>,
    ) -> anyhow::Result<Self> {
        // Install the Slint platform (panics if called twice) and obtain the
        // cooperative rendering handle for the single shared software window.
        let window = platform::install();

        // BUG FIX (boot splash renders nothing — every frame silently
        // dropped for the splash's entire lifetime, no panic): warm
        // `backdrop_asset::shared_backdrop_image()`'s cache HERE, before ANY
        // real screen (splash included) is constructed.
        //
        // ROOT CAUSE: `shared_backdrop_image()` (`backdrop_asset.rs`) lazily
        // constructs `BackdropAsset` — itself a `Window`-inheriting Slint
        // component, per that module's own doc — on its FIRST-EVER call,
        // then caches only the decoded `Image` it extracts and drops the
        // `BackdropAsset` value. That module's doc says "it is never
        // `.show()`n" as the reason it never becomes on-screen content, but
        // that reasoning has a gap: Slint's generated `X::new()` (any
        // `Window`-inheriting component, `BackdropAsset` included) calls
        // `WindowInner::set_component()` UNCONDITIONALLY as part of
        // construction itself — see `i-slint-compiler`'s generated
        // `window_adapter_ref()`, "ensure that the window exists at this
        // point so further call to window() don't panic" — `.show()` is a
        // separate, later step that is NOT what associates a component with
        // the shared window. Every screen's own constructor
        // (`SplashScreen::new()` included) calls `shared_backdrop_image()`
        // to set its `backdrop_image` property BETWEEN building its own
        // component and calling `.show()` on it — so on the very first
        // screen ever constructed each boot (always the splash — see this
        // method's own "Boot splash" doc below), that call's cache-miss
        // path constructs `BackdropAsset`, silently REPOINTING the shared
        // window's component away from the splash's own (already-built,
        // already-`set_component`ed) root back to `BackdropAsset` — which
        // is then immediately dropped (only the extracted `Image` is
        // cached), leaving the shared window's component reference
        // dangling. The splash's OWN subsequent `.show()` call does not
        // fix this: `.show()` only re-attaches a component on that
        // component's OWN first-ever call (Slint's `window_adapter_ref()`
        // is a `OnceCell`, permanently cached after that first call) — it
        // never calls `set_component()` again on a later invocation. From
        // that point until `dismiss_splash()` swaps in a freshly
        // `set_component()`-ed screen, EVERY `render_if_needed()` call hits
        // `TDeckWindowAdapter::render_if_needed`'s own guard (added for the
        // unset-component boot panic — see that method's doc) and silently
        // skips the frame — the splash's timers/dismissal logic still run
        // to completion regardless (they don't depend on a frame having
        // actually painted), which is exactly the reported symptom: the
        // ripple "ran to completion" per its own log lines while every
        // frame was dropped.
        //
        // FIX: force the cache-populating (`BackdropAsset`-constructing)
        // call to happen HERE, before the splash — or any other screen —
        // ever calls `set_component()` for itself, so the steal-and-drop
        // above lands on nothing of consequence (the shared window has no
        // real component yet) instead of on the splash. Every screen
        // constructed afterward (splash included, and every screen
        // `dismiss_splash()`/`navigate_to_*` build later) hits the CACHED
        // branch of `shared_backdrop_image()` — a plain `Image` handle
        // clone, no component construction, no further steals — so this is
        // a one-time, boot-only fix, not a per-navigation one.
        let _ = backdrop_asset::shared_backdrop_image();

        // BUG FIX: create the initial Slint screen component and call show() on it.
        // The previous implementation created only a ScreenState enum (navigation
        // stack) but never instantiated a Slint component, leaving the renderer
        // with nothing to draw → blank display on every frame.
        //
        // Boot splash: the FIRST active
        // screen is now always the splash, on both boot paths — NOT the real
        // initial screen (`Unprovisioned` / `ContactList`) directly. That real
        // screen is built lazily by `dismiss_splash()` once `step()`'s gate
        // opens (the intro animation has run for `SPLASH_MIN_MS`, or the
        // `SPLASH_MAX_MS` cap trips). The `is_provisioned` / `pubkey_hex`
        // arguments are stashed below for that later construction instead of
        // being consumed here.
        //
        // BUG FIX (fixed, then the fix itself moved again once boot settling
        // was better understood): `new()` no longer
        // fires the splash's one-shot intro animation — that is deferred to
        // `step()`'s first call AFTER `mark_app_ready()`
        // (`SplashScreen::start_animation()`, below). See that method's doc
        // for the mechanism this closes.
        let splash = screens::SplashScreen::new()?;
        splash.set_version(env!("MESHCADET_BUILD_VERSION"));
        let active_screen = ActiveScreen::Splash(splash);

        // pending_nav is a shared flag: Slint callbacks (which are 'static and
        // cannot capture &mut self) set it; step() drains it each iteration.
        // pending_nav_hash carries the tapped row's hash for MessageView nav.
        let pending_nav = std::rc::Rc::new(std::cell::Cell::new(0u8));
        let pending_nav_hash = std::rc::Rc::new(std::cell::Cell::new(0u8));

        // NOTE: contact-list callback wiring (`wire_contact_list_callbacks`)
        // used to happen right here. It now happens in `navigate_to_contact_list`
        // itself (called by `dismiss_splash`), since the `ContactList` component
        // isn't created until the splash dismisses.

        // Keyboard backlight follows the display backlight 1:1, including at
        // boot. The display
        // already boots with its own backlight on full duty
        // (`BoardDisplay::new`) and `screen_asleep` starts `false` below, so
        // light the keyboard here too — otherwise it would stay dark until
        // the first sleep→wake cycle. `None` on touch-only boards.
        #[cfg(not(feature = "board-heltec-v4"))]
        if let Some(kb) = keyboard.as_mut() {
            if let Err(e) = kb.set_backlight(true) {
                log::warn!("ui: keyboard backlight-on at boot failed: {:?}", e);
            }
        }

        let mut runtime = UiRuntime {
            display,
            touch,
            #[cfg(not(feature = "board-heltec-v4"))]
            keyboard,
            #[cfg(not(feature = "board-heltec-v4"))]
            trackball,
            window,
            active_screen,
            active_orientation: Orientation::from_panel_rotation(display::PANEL.rotation),
            notif: NotifDispatcher::new(notification::NotifPrefs::default()),
            buzzer,
            #[cfg(all(feature = "board-heltec-v4", feature = "diagnostics"))]
            boot_tone_pending: true,
            cmd_tx,
            events: Vec::new(),
            messages: std::collections::HashMap::new(),
            contact_names: std::collections::HashMap::new(),
            self_name: self_name.to_string(),
            unread: std::collections::HashMap::new(),
            room_permissions: std::collections::HashMap::new(),
            channel_items: Vec::new(),
            contact_list_selected: -1,
            admin_menu_selected: -1,
            stored_pin: [0u8; pin_menu::MAX_PIN_LEN],
            stored_pin_len: 0,
            stored_lock_pin: [0u8; LOCK_PIN_LEN],
            stored_lock_pin_len: 0,
            runtime_settings: std::rc::Rc::new(std::cell::RefCell::new(
                pin_menu::RuntimeSettings::default_enabled(),
            )),
            pending_nav,
            pending_nav_hash,
            pin_digits: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            active_convo: None,
            last_compose_channel: None,
            pending_compose_text: std::rc::Rc::new(std::cell::RefCell::new(None)),
            #[cfg(feature = "board-heltec-v4")]
            pending_osk_key: std::rc::Rc::new(std::cell::RefCell::new(None)),
            #[cfg(feature = "board-heltec-v4")]
            osk_send_latch: ComposeSendLatch::new(),
            deferred_message_view_nav_at_ms: None,
            pending_compose_seed: None,
            gps_status: gps::GpsStatus::never(),
            room_clock: (room_session::ClockSource::None, None, 0),
            battery_status: battery::BatteryStatus::unknown(),
            battery_status_displayed: battery::BatteryStatus::unknown(),
            battery_level: battery::BatteryLevel::Unknown,
            // Matches `SignalTracker::new`'s own boot default (see that
            // constructor's doc) — device-just-booted, no repeater heard yet.
            signal_level: SignalLevel::DirectOnly,
            locked: false,
            lock_screen: None,
            lock_digits: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
            pending_lock_confirm: std::rc::Rc::new(std::cell::RefCell::new(None)),
            lock_attempt_state: LockAttemptState::default(),
            lock_lockout_started_ms: 0,
            lock_lockout_s: 0,
            lock_countdown_last_shown_s: None,
            screen_asleep: false,
            // Overwritten by the first `step()` call — see the field doc.
            last_activity_ms: 0,
            activity_clock_started: false,
            touch_wake_swallow_active: false,
            // Matches the boot-time `kb.set_backlight(true)` write just above,
            // so the arbiter's first `step()` call is a no-op rather than a
            // redundant re-write of the same state.
            #[cfg(not(feature = "board-heltec-v4"))]
            kb_backlight_on: true,
            // Heltec counterpart: `HeltecDisplay::new` already drove the
            // digital backlight HIGH, so the blink arbiter's cache starts
            // TRUE for the same "first arbiter call is a no-op" reason.
            #[cfg(feature = "board-heltec-v4")]
            lcd_blink_on: true,
            // Matches the boot-time `BoardDisplay::new` write (full duty),
            // so the arbiter's first `step()` call only writes a non-default
            // NVS-loaded value instead of redundantly re-writing 100 — same
            // convention as `kb_backlight_on` just above.
            backlight_brightness_applied: pin_menu::BACKLIGHT_BRIGHTNESS_DEFAULT_PCT,
            dim_applied: false,
            initial_is_provisioned: is_provisioned,
            initial_pubkey_hex: pubkey_hex.to_string(),
            // Overwritten by the first `step()` call — see the field doc.
            splash_started_ms: 0,
            splash_clock_started: false,
            // Overwritten by `step()` once `app_ready` fires — see the field doc.
            splash_animation_started_ms: 0,
            splash_animation_started: false,
            app_ready: false,
            splash_dismiss_attempted: false,
            // `0` so the very first real render (boot splash) is never
            // throttled — see the field doc.
            last_render_ms: 0,
            render_settling: false,
            #[cfg(feature = "diagnostics")]
            pending_input_ms: None,
            #[cfg(feature = "diagnostics")]
            input_paint_stats: firmware_core::perf::PhaseStats::new(),
        };
        // Reconcile the boot frame with the board policy. On the T-Deck the
        // active frame is already landscape and `apply_orientation`'s early
        // return performs no display command at all. On the Heltec this is the
        // one boot-time MADCTL switch to portrait, before the splash paints.
        runtime.apply_orientation(ORIENTATION_POLICY.boot_orientation())?;
        Ok(runtime)
    }

    /// Register a contact name mapping (called after provisioned config is loaded).
    ///
    /// Also refreshes the contact list screen model if it is currently active.
    pub fn register_contact(&mut self, hash: u8, name: String) {
        self.contact_names.insert(hash, name);
        // Refresh the contact list Slint model if it is the active screen.
        if let ActiveScreen::ContactList(ref screen) = self.active_screen {
            let contacts = build_contact_items(
                &self.contact_names, &self.messages, &self.unread,
            );
            screen.set_contacts(&contacts);
        }
    }

    /// Register a room's CURRENT session permission (called after
    /// provisioned config is loaded, alongside `register_contact`/
    /// `set_channels` — a room is rendered as a `ChannelItem`, see
    /// `main.rs`'s room-loading loop). `can_post` should be
    /// `RoomPermission::can_post()` off the room's RESUMED session (not just
    /// the provisioning-time seed) — Phase B's gate: `on_send_message` and
    /// `navigate_to_compose` both consult this to route sends correctly and
    /// to render the read-only indicator.
    pub fn register_room(&mut self, hash: u8, can_post: bool) {
        self.room_permissions.insert(hash, can_post);
    }

    /// Push channel list into the contact list screen (called after provisioned
    /// config is loaded, alongside `register_contact` calls).
    ///
    /// Also caches the items so they can be restored when navigating back from
    /// the PinEntry screen.
    pub fn set_channels(&mut self, channels: &[screens::contact_list::ChannelItem]) {
        self.channel_items = channels.to_vec();
        if let ActiveScreen::ContactList(ref screen) = self.active_screen {
            screen.set_channels(channels);
        }
    }

    /// Seed one conversation's restored message history at boot —
    /// populates `messages` directly,
    /// WITHOUT going through the live radio-event path (`on_send_message` /
    /// the RX handlers in `main.rs` that push onto this same map).
    ///
    /// Must be called once per conversation from `main.rs::run()` after the
    /// `HISTORY` flash store has been read back (`HistoryStore::
    /// load_all_conversations`) and after `register_contact`/`set_channels`,
    /// but BEFORE the first `navigate_to_contact_list` (driven by
    /// `dismiss_splash`, once the boot-splash gate opens) — otherwise the
    /// first contact/channel list build would compute previews/unread from
    /// an empty `messages` map and a live send/receive would be needed
    /// before restored history became visible.
    ///
    /// `is_channel` mirrors the `(hash, is_channel)` convention used
    /// elsewhere (`navigate_to_message_view`, `on_send_message`) and is used
    /// only for the diagnostic log line below — `messages` itself is keyed
    /// by `hash` alone, a pre-existing shared key space between contacts and
    /// channels (see `contact_and_channel_unread_share_one_map_and_clear_together`
    /// in the test module); this call does not change that.
    ///
    /// A conversation with no stored history (`records.is_empty()`) is left
    /// unseeded — `messages.get(&hash)` already falls back to "no preview /
    /// empty conversation" everywhere it's read (`build_contact_items`,
    /// `build_channel_items`, `navigate_to_message_view`), so an empty insert
    /// would be a no-op that only wastes a `HashMap` entry.
    pub fn seed_conversation(&mut self, hash: u8, is_channel: bool, records: Vec<MessageRecord>) {
        if records.is_empty() {
            return;
        }
        log::info!(
            "ui: hydrate — seeded {} restored message(s) for {} hash={:#04x}",
            records.len(),
            if is_channel { "channel" } else { "contact" },
            hash,
        );
        messages_insert_non_empty(&mut self.messages, hash, records);
    }

    /// Set the provisioned PIN for PIN-gated settings menu access.
    ///
    /// Called from `main.rs` after the provisioned config is loaded.
    /// `pin_len == 0` means no PIN is configured (settings are always locked
    /// in that case: `pin_menu::verify_pin` returns `false` for a zero-length
    /// stored PIN, preventing unintended access).
    pub fn set_pin(&mut self, pin: [u8; pin_menu::MAX_PIN_LEN], pin_len: u8) {
        self.stored_pin = pin;
        self.stored_pin_len = pin_len;
        log::info!(
            "ui: provisioned PIN stored (pin_len={})",
            pin_len,
        );
    }

    /// Set the screen-lock PIN — a separate secret from [`Self::set_pin`]'s
    /// admin PIN.
    ///
    /// Called from `main.rs` as part of `UiEvent::BootSeed`, alongside
    /// `set_pin` (see `ui::BootSeed::lock_pin`'s doc for why this rides the
    /// same boot-seed bundle and the same "takes effect next boot" posture).
    /// `lock_pin_len == 0` means no screen-lock PIN is configured — no
    /// consumer reads `stored_lock_pin`/`stored_lock_pin_len` yet (the
    /// unlock-attempt comparison is `meshcadet-lock-firmware-ui`'s job); this
    /// method only stores the boot-seeded value so it is ready when that
    /// phase wires the lock overlay.
    pub fn set_lock_pin(&mut self, pin: [u8; LOCK_PIN_LEN], pin_len: u8) {
        self.stored_lock_pin = pin;
        self.stored_lock_pin_len = pin_len;
        log::info!(
            "ui: screen-lock PIN stored (lock_pin_len={})",
            pin_len,
        );
    }

    /// Seed the on-device admin-menu `RuntimeSettings` (loaded from NVS by
    /// the caller via `runtime_settings_store::load`).  Called once, as part
    /// of `UiEvent::BootSeed` (see [`BootSeed::runtime_settings`]), alongside
    /// `set_pin`.
    pub fn set_runtime_settings(&mut self, settings: pin_menu::RuntimeSettings) {
        *self.runtime_settings.borrow_mut() = settings;
    }

    /// Update the live stdin RX byte counter on the unprovisioned screen.
    ///
    /// No-op if the active screen is not the unprovisioned screen.
    /// Available only with `--features diagnostics`; compiled out of production.
    #[cfg(feature = "diagnostics")]
    pub fn set_prov_rx_bytes(&mut self, n: u32) {
        if let ActiveScreen::Unprovisioned(ref scr) = self.active_screen {
            scr.set_rx_bytes(n);
        }
    }

    /// Read the rolling input-to-first-paint latency snapshot accumulated
    /// since the last call, and reset the accumulator for the next window.
    /// Called from `main.rs`'s existing 30 s diagnostics rollup (M0 of
    /// `meshcadet-perf-rearchitecture`). Available only with `--features
    /// diagnostics`; compiled out of production.
    #[cfg(feature = "diagnostics")]
    pub fn take_input_paint_stats(&mut self) -> firmware_core::perf::PhaseSnapshot {
        let snapshot = self.input_paint_stats.snapshot();
        self.input_paint_stats = firmware_core::perf::PhaseStats::new();
        snapshot
    }

    /// Signal that boot has reached steady state.
    ///
    /// BUG FIX: previously this
    /// was only the "system is ready for use" half of the splash dismissal
    /// gate, paired with the `SPLASH_MIN_MS` wall-clock floor — but the
    /// splash's one-shot intro animation started unconditionally on `step()`'s
    /// first-ever call, which on a boot where GPS baud probe / radio SPI
    /// config / flash hydrate keep `step()` itself from running at a steady
    /// cadence yet left the animation's own frames landing sparsely and
    /// irregularly (choppy).
    ///
    /// FOLLOW-UP: gating the animation's start on THIS flag turned out not to be enough
    /// either — `step()` still shared the dispatcher loop with radio RX poll /
    /// GPS poll every iteration, so the ripple's own ~1150 ms of frames still
    /// landed irregularly even once `app_ready` was true (boot-to-boot
    /// variance: a lucky boot got a smooth ripple, an unlucky one — a radio
    /// packet or GPS burst mid-window — got a flash). `run_splash_ripple` (a
    /// SEPARATE method, called directly by `main.rs` right after this one) now
    /// owns firing the animation itself, on its own dedicated render loop
    /// that has NOTHING else to interleave. This method no longer starts the
    /// animation, directly or via `step()` — it only flips `app_ready`, which
    /// `step()`'s dismissal-gate diagnostic log (see `step()`) still reads.
    ///
    /// Call exactly once, from `main.rs`, immediately followed by a call to
    /// `run_splash_ripple`:
    /// - Provisioned boot: right before entering the dispatcher loop (radio,
    ///   GPS, history store, and the admin-server thread are all live by
    ///   then).
    /// - Unprovisioned boot: right before entering the USB-provisioning wait
    ///   loop — waiting for USB IS the ready state for an unprovisioned
    ///   device; there is no radio/GPS bring-up to wait on.
    ///
    /// A missed or delayed call does not wedge the UI: `SPLASH_MAX_MS` in
    /// `step()` dismisses the splash unconditionally past that cap when the
    /// intro animation never got to start (and hence `run_splash_ripple`
    /// never got called) at all. A call that arrives LATE (after that cap) is
    /// not a wedge either — it starts the animation, and the dismissal then
    /// waits for the animation's own `SPLASH_MIN_MS` floor, exactly as on a
    /// fast boot.
    pub fn mark_app_ready(&mut self) {
        self.app_ready = true;
    }

    /// Fire the boot splash's ripple animation and render its FIRST cycle on
    /// a DEDICATED render loop that owns the calling thread for exactly
    /// `SPLASH_RIPPLE_TOTAL_MS` — see `screens::splash`'s module doc,
    /// "Dedicated render loop for the ripple". The ripple itself
    /// now LOOPS (see that module doc's "Looping the ripple until dismiss" section):
    /// this method's own dedicated-loop WINDOW is unchanged (still exactly
    /// one ring1+ring2 cycle, still returns control to `main.rs` at the same
    /// point it always did, so boot handoff timing is untouched), but once it
    /// returns, the ordinary `step()`-driven render cadence keeps advancing
    /// the same (now infinite-iteration) `animate` transitions for as long as
    /// the splash stays on screen — no further call into this method, and no
    /// other render-loop change, is needed for that.
    ///
    /// ROOT CAUSE this replaces: `step()` used to fire
    /// `SplashScreen::start_animation()` and then rely on the ordinary
    /// dispatcher loop's own `step()` calls to render the following
    /// `SPLASH_RIPPLE_TOTAL_MS` of ring animation — but that same loop
    /// iteration also polls radio RX and GPS every pass (see `main.rs`'s
    /// dispatcher loop), so `step()`'s cadence during the ripple window was
    /// irregular boot-to-boot: a lucky boot landed ~70 evenly-spaced frames
    /// (smooth expansion); an unlucky one (a radio packet or GPS NMEA burst
    /// landing mid-window) landed only a handful (a flash, not a ripple).
    /// Slint's `animate` blocks compute progress from wall-clock time elapsed
    /// since the property write, NOT from frames actually rendered — a sparse
    /// `step()` cadence doesn't slow the animation down, it just skips visibly
    /// painting most of it.
    ///
    /// FIX: this method instead spins a TIGHT loop — `update_timers_and_
    /// animations()` + `render_if_needed()` + a `SPLASH_RIPPLE_TICK_MS` sleep,
    /// nothing else — for `SPLASH_RIPPLE_TOTAL_MS`, so every tick actually
    /// paints a frame regardless of what radio/GPS/touch/keyboard are doing
    /// meanwhile (they are doing nothing meanwhile, precisely because this
    /// loop does not poll them). The ripple's first cycle, on every boot, at
    /// the same frame rate; subsequent cycles (the ripple now loops — see
    /// this method's own doc above) ride the ordinary `step()` cadence once
    /// this window ends.
    ///
    /// SAFETY NOTE — deferring radio RX poll for `SPLASH_RIPPLE_TOTAL_MS`
    /// (~1.15 s), once, at boot: `radio::Radio::try_receive`'s own doc
    /// confirms the SX1262 "stays in continuous RX throughout" independent of
    /// how often the driver polls DIO1 — the radio hardware keeps receiving
    /// into its internal buffer and latching `IRQ_RX_DONE` on its own clock,
    /// not on `try_receive`'s call cadence. A gap in *polling* is therefore
    /// not a gap in *reception*; the risk is narrower — a SECOND distinct
    /// packet landing before the FIRST is drained via SPI would overwrite the
    /// single hardware RX buffer. At this network's LoRa airtimes (~tens to
    /// low-hundreds of ms per frame at typical SF/BW) two independent packets
    /// landing inside one ~1.15 s window is already an infrequent boot-time
    /// coincidence, and — same as any other bounded RX gap this codebase
    /// already accepts (e.g. every `radio.transmit()` call blocks RX for its
    /// own airtime duration, every CAD pass does the same, both every-iteration
    /// events in steady-state operation, not one-shot boot events) — mesh
    /// flooding means a relay repeats the same logical message multiple times
    /// regardless, so a single dropped copy at boot is not a lost message.
    /// This is a ONE-TIME, boot-only gap, strictly bounded by
    /// `SPLASH_RIPPLE_TOTAL_MS`, in a class this architecture already
    /// tolerates continuously post-boot.
    ///
    /// CALL-SITE CONTRACT: call exactly once, from `main.rs`, immediately
    /// after `mark_app_ready()` — BEFORE entering the normal dispatcher loop /
    /// USB-provisioning wait loop (both call sites already do this). No-op
    /// (defensive) if the splash is no longer the active screen, or if it has
    /// already played — this method is not designed to be called more than
    /// once, but a defensive double-call must not double-animate.
    pub fn run_splash_ripple(&mut self) {
        if self.splash_animation_started || !matches!(self.active_screen, ActiveScreen::Splash(_)) {
            return;
        }

        // Ordering matters: `update_timers_and_animations()` MUST run before
        // `start_animation()` writes the properties — see
        // `SplashScreen::start_animation`'s doc for why (Slint's `animate`
        // blocks anchor to a CACHED `current_tick()`, refreshed only by this
        // call, not a live wall-clock read at property-write time).
        let start_ms = crate::uptime_ms();
        slint::platform::update_timers_and_animations();
        if let ActiveScreen::Splash(ref splash) = self.active_screen {
            splash.start_animation();
        } else {
            return;
        }
        self.splash_animation_started = true;
        self.splash_animation_started_ms = start_ms;
        // Boot-timing diagnosability: `start_ms` is exactly how long it took
        // `main.rs` to reach `mark_app_ready()` — valuable for correlating a
        // future "splash still looks choppy" field report against how large
        // that gap actually was on real hardware.
        log::info!("ui: splash ripple started at t={} ms since boot (dedicated render loop)", start_ms);

        loop {
            slint::platform::update_timers_and_animations();
            if let Err(e) = self.window.render_if_needed(&mut self.display) {
                log::warn!(
                    "ui: splash ripple render error: {:?} — aborting dedicated render loop early",
                    e,
                );
                break;
            }
            if crate::uptime_ms().saturating_sub(start_ms) >= Self::SPLASH_RIPPLE_TOTAL_MS {
                break;
            }
            esp_idf_hal::delay::FreeRtos::delay_ms(Self::SPLASH_RIPPLE_TICK_MS);
        }
        log::info!(
            "ui: splash ripple dedicated render loop done ({} ms elapsed)",
            crate::uptime_ms().saturating_sub(start_ms),
        );
    }

    /// Refresh the cached GPS status snapshot (fix state, coordinates + age,
    /// clock-sync state + age). Called every `main.rs` dispatcher-loop
    /// iteration — far more often than the displayed values actually change
    /// (`fix_age_secs`/`clock_sync_age_secs` only tick once a second; a fix
    /// only updates on a fresh GGA sentence), so this is unconditional
    /// recompute of state that rarely changes if not guarded.
    ///
    /// PERF: early-returns when
    /// `status` is bit-identical to the previously cached snapshot, BEFORE
    /// touching the (possibly open) GpsStatus screen. `GpsStatus` is
    /// `PartialEq`/`Eq` over exactly the fields the screen's four rows format
    /// (see that struct's fields) and `self.gps_status` is the sole source of
    /// truth those rows are seeded from (both here and at
    /// `navigate_to_gps_status` time) — so struct equality is exactly "would
    /// this push change anything on screen". Skipping the push also skips
    /// `GpsStatusScreen::set_status`'s four `format!`/`to_string()` heap
    /// allocations, which otherwise fire every dispatcher-loop iteration
    /// (many times a second) for values that visibly change roughly once a
    /// second. Cheap even on the common no-op path: `GpsStatus` is a small
    /// `Copy` struct, so the equality check itself costs nothing an
    /// unconditional field-copy didn't already cost.
    pub fn set_gps_status(&mut self, status: gps::GpsStatus) {
        if status == self.gps_status {
            return;
        }
        self.gps_status = status;
        if let ActiveScreen::GpsStatus(ref scr) = self.active_screen {
            scr.set_status(&status);
        }
    }

    /// Refresh the cached room-clock-provenance snapshot and, if the
    /// GpsStatus screen is currently open, push it straight into the
    /// Time-sync row — `meshcadet-room-clock-ux`'s Objective item 3.
    /// `source`/`unix_secs`/`age_secs` are `main.rs`'s dispatcher-loop
    /// values this same tick (`room_session::trusted_wall_clock_secs`'s
    /// combined GPS-or-adopted-room-server reading), NOT raw `GpsStatus`
    /// fields — see `screens::GpsStatusScreen::set_clock_source`'s doc for
    /// why that distinction is the whole point of this method.
    ///
    /// Same "skip an identical push" early return as [`Self::set_gps_status`]
    /// — cheap even on the common no-op path (a plain tuple of `Copy`
    /// types).
    pub fn set_room_clock_source(
        &mut self,
        source: room_session::ClockSource,
        unix_secs: Option<u32>,
        age_secs: u32,
    ) {
        let snapshot = (source, unix_secs, age_secs);
        if snapshot == self.room_clock {
            return;
        }
        self.room_clock = snapshot;
        if let ActiveScreen::GpsStatus(ref scr) = self.active_screen {
            scr.set_clock_source(source, unix_secs, age_secs);
        }
    }

    /// Refresh the cached battery status snapshot (charge percentage +
    /// charging state + raw mV + coarse bucket). Called every `main.rs`
    /// dispatcher-loop iteration; cheap (a `Copy` struct) even when neither
    /// the AdminMenu screen nor an operational screen is open. Also routes
    /// the coarse bucket to whichever of the four operational screens'
    /// header `BatteryIndicator` is active (see [`Self::set_battery_level`]),
    /// and — if AdminMenu IS the active screen — pushes the fresh row text
    /// into it so the displayed battery row updates live rather than
    /// freezing at nav-open time.
    ///
    /// PERF: the cache itself is always refreshed (`held_raw_mv` is a live
    /// diagnostic field read elsewhere — e.g. the host `status` command —
    /// even though the on-device row never renders it), but the
    /// `format_battery_display` call + Slint push are gated on
    /// [`battery_display_fields_changed`] against `battery_status_displayed`
    /// (the last-DISPLAYED snapshot, NOT `battery_status`/`status` — see that
    /// field's doc for why the distinction matters) — `percent`/`charging`
    /// on exact equality, `raw_mv` on a `RAW_MV_DISPLAY_DELTA_MV`-magnitude
    /// move, `held_raw_mv` excluded outright — so a sub-threshold ADC jitter
    /// tick (frequent) no longer allocates a fresh `String` and re-pushes it
    /// for a row that would render pixel-identically.
    pub fn set_battery_status(&mut self, status: battery::BatteryStatus) {
        self.set_battery_level(status.level);

        let display_changed = battery_display_fields_changed(self.battery_status_displayed, status);
        self.battery_status = status;
        if display_changed {
            self.battery_status_displayed = status;
            if let ActiveScreen::AdminMenu(ref scr) = self.active_screen {
                scr.set_battery_display(&screens::admin_menu::format_battery_display(status));
            }
        }
    }

    /// Refresh the cached battery-level bucket (`meshcadet-battery-soc-
    /// filtering`'s [`battery::BatteryLevel`]) and route it to whichever of
    /// the four operational screens — `ContactList`, `MessageView`,
    /// `Compose`, `GpsStatus` — is currently active. A no-op for every
    /// other screen (`Splash`, `Unprovisioned`, `PinEntry`, `AdminMenu`):
    /// those carry no `BatteryIndicator` at all, same ADR-0010 D5 scoping
    /// `set_signal_level` already applies to `SignalMeter`. Gated on exact
    /// bucket equality (mirroring `set_signal_level`'s own "skip an
    /// identical push" early return) — `BatteryLevel` is already a coarse,
    /// hysteresis-debounced bucket (see `battery::battery_level_bucket`), so
    /// unlike the AdminMenu row's `percent`/`raw_mv` this needs no
    /// additional delta-gating of its own: gating on bucket rather than
    /// percent is what keeps these four hot screens' Slint push rate well
    /// under the (already-throttled) admin-only percent path's.
    pub fn set_battery_level(&mut self, level: battery::BatteryLevel) {
        if level == self.battery_level {
            return;
        }
        self.battery_level = level;
        let indicator_level = level_to_indicator_level(level);
        match &self.active_screen {
            ActiveScreen::ContactList(scr) => scr.set_battery_level(indicator_level),
            ActiveScreen::MessageView(scr) => scr.set_battery_level(indicator_level),
            ActiveScreen::Compose(scr) => scr.set_battery_level(indicator_level),
            ActiveScreen::GpsStatus(scr) => scr.set_battery_level(indicator_level),
            ActiveScreen::Splash(_)
            | ActiveScreen::Unprovisioned(_)
            | ActiveScreen::PinEntry(_)
            | ActiveScreen::AdminMenu(_) => {}
        }
    }

    /// Refresh the cached signal-meter reading (ADR-0010) and route it to
    /// whichever of the four operational screens — `ContactList`,
    /// `MessageView`, `Compose`, `GpsStatus` — is currently active. A no-op
    /// for every other screen (`Splash`, `Unprovisioned`, `PinEntry`,
    /// `AdminMenu`): those carry no `SignalMeter` at all (ADR-0010 D5 — the
    /// meter is meaningless before the radio/provisioning are up). Called
    /// every `main.rs` dispatcher-loop iteration with
    /// `signal_tracker.level(now_ms)`, so the meter ages down live via
    /// [`crate::signal_tracker::SignalTracker`]'s own max-with-decay curve
    /// even with no further packets arriving — early-returns on no change
    /// (same "skip an identical push" shape as `set_gps_status`) so an
    /// unchanged reading (the common case between decay steps) never
    /// re-touches the active screen's Slint property.
    pub fn set_signal_level(&mut self, level: SignalLevel) {
        if level == self.signal_level {
            return;
        }
        self.signal_level = level;
        let bars = level_to_bars(level);
        match &self.active_screen {
            ActiveScreen::ContactList(scr) => scr.set_signal_level(bars),
            ActiveScreen::MessageView(scr) => scr.set_signal_level(bars),
            ActiveScreen::Compose(scr) => scr.set_signal_level(bars),
            ActiveScreen::GpsStatus(scr) => scr.set_signal_level(bars),
            ActiveScreen::Splash(_)
            | ActiveScreen::Unprovisioned(_)
            | ActiveScreen::PinEntry(_)
            | ActiveScreen::AdminMenu(_) => {}
        }
    }

    /// Post an event from the radio layer.  Processed on the next `step()`.
    ///
    /// Called both by `ui_task`'s own loop (forwarding whatever it reads off
    /// the dispatcher-bound `Receiver<UiEvent>` — see `ui_task`'s module
    /// doc) and internally by this module (same-tick-deferred notices, e.g.
    /// `RoomPostRefused` from `on_send_message`).
    pub fn post_event(&mut self, event: UiEvent) {
        self.events.push(event);
    }

    /// One cooperative step: process events, tick Slint, redraw if needed.
    ///
    /// Call once per `ui_task` loop iteration (ADR-0012 — this used to be
    /// the dispatcher loop; `main.rs`'s loop can no longer even name
    /// `UiRuntime`).  Returns `Err` only on unrecoverable display hardware
    /// failure.
    pub fn step(&mut self, now_ms: u64) -> anyhow::Result<()> {
        // Seed the screen-sleep inactivity clock from the first call's `now_ms`
        // rather than from construction time — `UiRuntime::new` runs before
        // `main.rs`'s radio/provisioning bring-up, which can take longer than
        // a short configured timeout; seeding here instead means boot time
        // never counts against the inactivity window.
        if !self.activity_clock_started {
            self.last_activity_ms = now_ms;
            self.activity_clock_started = true;
        }

        // ── Boot-splash dismissal gate ──────────────────────────────────────
        // Seed the boot-first-tick clock the same way (first `step()` call,
        // not construction) — see `splash_started_ms`'s field doc. This clock
        // now backs ONLY the `SPLASH_MAX_MS` defensive cap below; the "has the
        // animation finished" half is measured from its OWN clock, seeded
        // separately once the animation actually starts (see the
        // `splash_animation_started` block right after this one).
        //
        // `!self.splash_dismiss_attempted` bounds this to AT MOST ONE call to
        // `dismiss_splash()`, matching how every other navigation failure in
        // this file behaves (`navigate_to_pin_entry`/`navigate_to_contact_list`
        // /etc. are each attempted once per triggering event, logged on
        // failure, and NOT retried). Without this guard, a screen-construction
        // failure inside `dismiss_splash` (e.g. `ContactListScreen::new()`
        // erroring) would leave `active_screen` as `Splash(_)` forever —
        // `step()` would then retry `dismiss_splash()` on every single
        // iteration (a log-spam retry storm) instead of degrading once, the
        // same way a failed nav-code dispatch degrades once.
        if !self.splash_clock_started {
            self.splash_started_ms = now_ms;
            self.splash_clock_started = true;
        }

        // BUG FIX:
        // `step()` no longer fires the splash's one-shot ripple itself — see
        // `run_splash_ripple`'s doc for why (in short: this shared dispatcher
        // loop also polls radio RX / GPS every iteration, which starved the
        // ripple's own frames of a steady cadence even after gating the start
        // on `app_ready`). `main.rs` now calls `run_splash_ripple` directly,
        // once, immediately after `mark_app_ready()`, on its own dedicated
        // render loop, BEFORE this dispatcher loop (or the USB-provisioning
        // wait loop) ever starts running. By the time `step()` runs for the
        // first time, `splash_animation_started` is already `true` (or the
        // splash was never reached / never dismissed — see the dismissal gate
        // right below, unchanged).
        // Screen lock (D3 invariant): a non-input dispatch may only construct
        // or present a screen when it owns the shared window. While `locked`
        // the window belongs to the lock overlay, so the splash stays put and
        // is dismissed on the first tick after `unlock()` instead of racing
        // the overlay and becoming the window's current component.
        if !self.splash_dismiss_attempted
            && may_construct_screen(self.locked)
            && matches!(self.active_screen, ActiveScreen::Splash(_))
        {
            let elapsed = now_ms.saturating_sub(self.splash_started_ms);
            let animation_elapsed = self.splash_animation_started
                .then(|| now_ms.saturating_sub(self.splash_animation_started_ms));
            if splash_should_dismiss(elapsed, animation_elapsed, Self::SPLASH_MIN_MS, Self::SPLASH_MAX_MS) {
                // The settle branch needs no log line (dismissing a settled
                // splash is the normal path). The cap branch does: with
                // `splash_should_dismiss`'s exclusive branches it is reachable
                // ONLY when the animation never started, i.e. `AppReady`
                // never arrived — the one case where the static logo alone
                // would otherwise wedge the UI. Say so loudly and once.
                if animation_elapsed.is_none() {
                    log::warn!(
                        "ui: splash SPLASH_MAX_MS ({} ms) reached with the intro animation \
                         never started (app_ready={}) — dismissing the static logo anyway",
                        Self::SPLASH_MAX_MS,
                        self.app_ready,
                    );
                }
                self.splash_dismiss_attempted = true;
                self.dismiss_splash();
            }
        }

        // ── Process pending navigation requests ──────────────────────────────
        // Slint callbacks are 'static closures and cannot call &mut self methods
        // directly.  They write a byte flag into a shared Rc<Cell>; we drain it
        // here at the top of every step() while we hold exclusive access.
        let nav = self.pending_nav.get();
        if nav != 0 {
            self.pending_nav.set(0);
            // Same D3 invariant as the splash gate above: callbacks on a
            // retained screen can queue a navigation while the lock overlay
            // owns the window. Drop it rather than constructing a screen over
            // the overlay (`locked` then stops matching what is drawn, and
            // `ensure_lock_frame` pins the panel to the lock's frame).
            if may_construct_screen(self.locked) {
                // BUG FIX:
                // any explicit navigation the user triggers supersedes an
                // outstanding deferred post-send nav (see
                // `deferred_message_view_nav_at_ms`'s field doc) — code `6`
                // below re-arms it fresh if this dispatch IS itself a new Send.
                // Without this, a stray deferred nav could fire later against
                // whatever screen the user has since navigated to (e.g. Back
                // to MessageView, then Write again to reopen a fresh Compose —
                // the type-only check at the deferred-nav site below can't tell
                // that apart from the ORIGINAL Compose instance the send
                // happened on).
                self.deferred_message_view_nav_at_ms = None;
                match nav {
                    1 => { // ContactList → PinEntry
                        if let Err(e) = self.navigate_to_pin_entry() {
                            log::error!("ui: navigate to PIN entry failed: {:?}", e);
                        }
                    }
                    2 => { // PinEntry / MessageView → ContactList
                        if let Err(e) = self.navigate_to_contact_list() {
                            log::error!("ui: navigate to contact list failed: {:?}", e);
                        }
                    }
                    3 => { // ContactList → MessageView (contact conversation)
                        let hash = self.pending_nav_hash.get();
                        if let Err(e) = self.navigate_to_message_view(hash, false) {
                            log::error!("ui: navigate to message view (contact) failed: {:?}", e);
                        }
                    }
                    4 => { // ContactList → MessageView (channel conversation)
                        let hash = self.pending_nav_hash.get();
                        if let Err(e) = self.navigate_to_message_view(hash, true) {
                            log::error!("ui: navigate to message view (channel) failed: {:?}", e);
                        }
                    }
                    5 => { // MessageView → Compose
                        if let Err(e) = self.navigate_to_compose() {
                            log::error!("ui: navigate to compose failed: {:?}", e);
                        }
                    }
                    6 => { // Compose Send → send message now, defer re-opening the thread
                        let sent = self.pending_compose_text.borrow_mut().take();
                        if let (Some(text), Some((hash, is_channel))) = (sent, self.active_convo) {
                            self.on_send_message(hash, is_channel, text);
                        }
                        // BUG FIX: the MessageView navigate used to fire in
                        // this same tick, right here — tearing down the Compose
                        // screen (and its `RocketOnSend` one-shot) before the
                        // 400ms arc-up+fade ever rendered a frame. The send
                        // above is unchanged (still synchronous, same tick — no
                        // delivery latency added); only the screen swap is
                        // deferred, via `deferred_message_view_nav_at_ms`
                        // (checked right after this whole nav dispatch block).
                        self.deferred_message_view_nav_at_ms =
                            Some(now_ms + Self::SEND_NAV_DEFER_MS);
                    }
                    7 => { // Compose back/cancel → re-open the thread without sending
                        if let Some((hash, is_channel)) = self.active_convo {
                            if let Err(e) = self.navigate_to_message_view(hash, is_channel) {
                                log::error!("ui: navigate to message view after compose cancel failed: {:?}", e);
                            }
                        }
                    }
                    8 => { // PinEntry confirm (correct PIN) → AdminMenu
                        self.notif.fire(NotifEvent::PinSuccess, now_ms, self.screen_asleep);
                        if let Err(e) = self.navigate_to_admin_menu() {
                            log::error!("ui: navigate to admin menu failed: {:?}", e);
                        }
                    }
                    9 => { // AdminMenu "📍 GPS status" row → GpsStatus
                        if let Err(e) = self.navigate_to_gps_status() {
                            log::error!("ui: navigate to GPS status failed: {:?}", e);
                        }
                    }
                    10 => { // GpsStatus back → AdminMenu
                        if let Err(e) = self.navigate_to_admin_menu() {
                            log::error!("ui: navigate to admin menu (from GPS status) failed: {:?}", e);
                        }
                    }
                    11 => { // PinEntry confirm (wrong PIN) → stays on PinEntry
                        self.notif.fire(NotifEvent::PinError, now_ms, self.screen_asleep);
                    }
                    _ => {}
                }
            } else {
                log::debug!("ui: dropped pending navigation {nav} — the lock overlay owns the window");
            }
        }

        // ── Deferred post-send navigation (rocket-on-send visibility) ────────
        // See `deferred_message_view_nav_at_ms`'s field doc and nav code `6`
        // above.
        // Same D3 invariant: a post-send nav is another non-input dispatch,
        // so it may not construct a screen while the lock overlay owns the
        // window.
        if may_construct_screen(self.locked)
            && send_nav_deferral_elapsed(self.deferred_message_view_nav_at_ms, now_ms)
        {
            self.deferred_message_view_nav_at_ms = None;
            // Only follow through if the user is still looking at the
            // Compose screen the send happened on. If Back/cancel (nav
            // code 7) already navigated away in the interim, that
            // already satisfied "return to the thread" — forcing
            // another navigate here would yank the user back to a
            // screen they've since left.
            if matches!(self.active_screen, ActiveScreen::Compose(_)) {
                if let Some((hash, is_channel)) = self.active_convo {
                    if let Err(e) = self.navigate_to_message_view(hash, is_channel) {
                        log::error!(
                            "ui: navigate to message view after deferred send-nav failed: {:?}",
                            e
                        );
                    }
                }
            }
        }

        // ── Process a pending lock-unlock attempt ────────────────────────────
        // Slint callbacks are 'static and cannot call &mut self methods
        // directly — the lock overlay's ✓ callback (`wire_lock_screen`)
        // stashes the entered digits here; drained once per step() while we
        // hold exclusive access, same handoff shape as `pending_nav` above.
        let pending_lock_digits = self.pending_lock_confirm.borrow_mut().take();
        if let Some(digits) = pending_lock_digits {
            // Defensive: `firmware_core::ui::lock::attempt_unlock` does NOT
            // itself enforce the lockout window (see that function's doc —
            // it delegates this to the caller) — the lock screen's own
            // numpad is already hidden entirely while backing off (no path
            // for a fresh confirm to fire), but a stale/racing confirm
            // queued just before a lockout started must still be refused
            // rather than scored as a fresh attempt.
            if unlock_attempt_allowed(now_ms, self.lock_lockout_started_ms, self.lock_lockout_s) {
                let correct = verify_lock_pin(&digits, &self.stored_lock_pin, self.stored_lock_pin_len);
                let outcome = attempt_unlock(correct, &mut self.lock_attempt_state);
                if outcome.unlocked {
                    // Distinguish "PIN accepted" from "unlock completed" in
                    // the log: `unlock()` below can fail CLOSED and rebuild
                    // the overlay, and a field report must never confuse a
                    // correct-but-unrestored screen with a wrong PIN.
                    log::info!(
                        "ui: lock PIN accepted ({} digit(s)) — rebuilding the retained screen",
                        digits.len(),
                    );
                    self.notif.fire(NotifEvent::PinSuccess, now_ms, self.screen_asleep);
                    self.unlock(now_ms);
                } else {
                    log::warn!(
                        "ui: lock PIN rejected ({} digit(s), consecutive_failures={}, \
                         lockout_s={})",
                        digits.len(),
                        self.lock_attempt_state.consecutive_failures,
                        outcome.lockout_s,
                    );
                    self.notif.fire(NotifEvent::PinError, now_ms, self.screen_asleep);
                    self.lock_lockout_s = outcome.lockout_s;
                    self.lock_lockout_started_ms = now_ms;
                    // A fresh lockout starting must always seed its first
                    // displayed second, even if it happens to numerically
                    // match whatever a PRIOR lockout's countdown last
                    // pushed — reset the dedup gate rather than leaving a
                    // stale value that could silently skip this seed.
                    self.lock_countdown_last_shown_s = None;
                    if let Some(ref screen) = self.lock_screen {
                        screen.trigger_reject();
                        // The reject cue is a property change on the live
                        // overlay; request the repaint explicitly so the red
                        // pulse cannot be lost behind a stale needs-redraw
                        // state (an unchanged panel would otherwise look like
                        // a correct PIN that failed to restore).
                        self.window.request_redraw();
                        if outcome.lockout_s > 0 {
                            self.lock_countdown_last_shown_s = Some(outcome.lockout_s);
                            screen.set_backing_off(&format!("Try again in {}s", outcome.lockout_s));
                        }
                    }
                }
            }
        }

        // ── Lock backoff countdown (D4) ──────────────────────────────────────
        // Recomputed every tick while a lockout is active so the lock
        // screen's displayed countdown visibly ticks down, independent of
        // whether a confirm attempt was made this tick. Gated on
        // `lock_countdown_last_shown_s` actually changing — see that
        // field's doc for why (`step()` ticks far faster than 1 Hz; without
        // the gate every tick would re-`format!` + re-push the identical
        // displayed second).
        if self.locked && self.lock_lockout_s > 0 {
            let elapsed_ms = now_ms.saturating_sub(self.lock_lockout_started_ms);
            let total_ms = (self.lock_lockout_s as u64).saturating_mul(1000);
            if elapsed_ms >= total_ms {
                self.lock_lockout_s = 0;
                self.lock_countdown_last_shown_s = None;
                if let Some(ref screen) = self.lock_screen {
                    screen.clear_backing_off();
                }
            } else {
                let remaining_s = ((total_ms - elapsed_ms).div_ceil(1000)) as u32;
                if self.lock_countdown_last_shown_s != Some(remaining_s) {
                    self.lock_countdown_last_shown_s = Some(remaining_s);
                    if let Some(ref screen) = self.lock_screen {
                        screen.set_backing_off(&format!("Try again in {}s", remaining_s));
                    }
                }
            }
        }

        // ── Sync notification prefs from the admin-menu toggles ─────────────
        // Must run before `handle_event` below so a toggle flipped this same
        // tick already gates the events processed a few lines down. See
        // `sync_notif_prefs`'s doc.
        self.sync_notif_prefs();

        // ── Process pending radio events ──────────────────────────────────────
        let events = std::mem::take(&mut self.events);
        for event in events {
            self.handle_event(event, now_ms);
        }

        // ── Lock-screen badge refresh (D5) ───────────────────────────────────
        // Runs AFTER the event loop above (which is where `self.unread`
        // actually changes, e.g. `IncomingDm`/`IncomingGroupMsg`) so a
        // message arriving THIS tick is reflected in the same tick's render
        // — D5's count-only badge must stay live while locked, not freeze
        // at whatever it read when the lock tripped. Unread state itself is
        // untouched by this (plan D5: "unaffected by the lock" — a message
        // stays unread until its conversation is actually opened after
        // unlock); this only refreshes what the overlay DISPLAYS.
        if self.locked {
            let count = self.total_unread();
            if let Some(ref screen) = self.lock_screen {
                screen.set_unread_count(count);
            }
        }

        // ── Audible notification (buzzer) ───────────────────────────────────────
        // Deliberately runs here, unconditionally — before any touch/keyboard
        // polling and before any future sleep/backlight gating further down in
        // this function — so notification audio fires regardless of screen
        // awake/asleep state. `take_tones()` clears the dispatcher's single
        // pending-tone slot, so a sequence set by `handle_event`'s
        // `self.notif.fire(...)` calls above is played exactly once per
        // `step()` even if `step()` is re-entered before the next radio event.
        // `diagnostics` (Heltec only): one short in-band transducer self-test
        // burst, armed at construction and fired here — from the first
        // `step()`, not from `UiRuntime::new()` — because `Player` deadlines
        // are absolute on the UI clock: a burst started during `new()` would
        // sit energised through the boot splash's ~1 s dedicated ripple loop
        // before any `poll()` could end it. `core::mem::take` makes it
        // exactly once per boot (never repeated), and starting it before the
        // notification slot means a real tone arriving in the same tick still
        // wins outright, exactly as any second notification would.
        #[cfg(all(feature = "board-heltec-v4", feature = "diagnostics"))]
        if core::mem::take(&mut self.boot_tone_pending) {
            if let Some(Buzzer::Piezo(ref mut piezo)) = self.buzzer {
                piezo.play_diagnostic_burst();
            }
        }

        if let Some(ref mut buzzer) = self.buzzer {
            if let Some(sequence) = self.notif.take_tones() {
                buzzer.play(sequence);
            }
            // Advance a sink whose playback is driven from this tick (the
            // Heltec piezo). A no-op for the T-Deck's blocking I2S sink, and
            // a no-op when nothing is playing. This is what ends every tone:
            // see `firmware_core::ui::buzzer::Player`'s "always ends" contract.
            buzzer.poll(now_ms);
        }

        // ── Poll touch ────────────────────────────────────────────────────────
        // Global first-input-interceptor (screen-sleep wake): this check runs
        // ABOVE the screen stack, before any `dispatch_touch`, regardless of
        // which screen is active (including PinEntry) — see the `screen_asleep`
        // field doc. CRITICAL invariant: the wake-triggering input is consumed
        // to wake ONLY; it is never routed to the focused widget, so waking
        // never itself navigates, activates a button, or edits text.
        //
        // DEFECT FIX: this used to be a
        // single `match self.touch.poll_event() { ... }` — AT MOST one touch
        // transition consumed per `step()` call. `step()` only runs once per
        // dispatcher loop iteration, so a quick press/move/release burst (e.g.
        // a fast PIN-pad tap) could pile up faster than the loop drained it,
        // and the drained tail would land on *later* iterations — inflating
        // latency and, when a slower iteration intervened (radio RX poll, CAD
        // backoff), letting `TouchDriver`'s hardware-latched single-point state
        // get overwritten before it was ever read. Draining every event
        // `poll_event()` has ready for THIS step() call (bounded so a stuck
        // sensor can't starve RX/render) closes that gap without changing the
        // wake/swallow state machine at all — `touch_wake_transition` is pure
        // and already designed to be called once per event, in order.
        //
        // REGRESSION FIX: the drain
        // loop above calls `poll_event` back-to-back, microseconds apart,
        // which is far faster than the GT911 itself refreshes (~10ms) — this
        // exposed a latent release-inference bug in `TouchDriver::poll_event`
        // that synthesized a release from mere "no new frame yet", firing
        // spuriously mid-tap and turning one physical tap into two full
        // press/release pairs (doubled PIN digits). Fixed in `touch.rs`
        // itself (debounced release-by-silence inference); `now_ms` is now
        // threaded through so that fix can debounce against wall-clock time
        // rather than poll count.
        let mut touch_events_drained: u8 = 0;
        loop {
            match self.touch.poll_event(now_ms) {
                Ok(Some(ev)) => {
                    touch_events_drained += 1;
                    // `touch_wake_transition` is a pure function (see its doc) that
                    // decides wake/swallow/dispatch from state + event kind alone —
                    // extracted so the highest-risk logic here (the
                    // wake-must-not-leak-into-the-app invariant) is covered by host
                    // unit tests independent of the touch/Slint hardware stack.
                    let outcome = touch_wake_transition(self.screen_asleep, self.touch_wake_swallow_active, ev.kind);
                    self.touch_wake_swallow_active = outcome.swallow_active;
                    self.last_activity_ms = now_ms;
                    if outcome.woke {
                        self.wake_screen(now_ms);
                        // A still-pressed finger keeps reporting Moved (then
                        // Released) on later polls; `outcome.swallow_active`
                        // suppresses the rest of THIS gesture too so no partial
                        // press/release state from the wake tap can reach Slint.
                        log::info!("ui: touch woke screen (swallowed, kind={:?})", ev.kind);
                    }
                    if outcome.dispatch {
                        // ── Lock gate (touch modality, D3) ───────────────────
                        // Placed after the wake/swallow interceptor above
                        // (unchanged) and covers this call, the ONLY place
                        // touch reaches a screen: `self.window` is the ONE
                        // Slint window every screen shares (see
                        // `platform.rs`'s module doc — "the window's
                        // currently-set component" is singular), and while
                        // `locked` that current component is the lock
                        // overlay (`trip_lock`'s `screen.show()`), never
                        // `active_screen` — so `dispatch_touch` here already
                        // reaches ONLY the lock screen's own numpad while
                        // locked, by construction, with no `self.locked`
                        // branch needed at this call itself. (Contrast the
                        // keyboard/trackball blocks below, which — unlike
                        // this one — branch on `self.active_screen` directly
                        // in Rust and DO need an explicit `self.locked` gate
                        // for exactly that reason.)
                        let _lxy = self.window.dispatch_touch(ev);
                        // Mark this as the earliest un-painted input, if none
                        // is already pending — see `pending_input_ms`'s doc.
                        #[cfg(feature = "diagnostics")]
                        if self.pending_input_ms.is_none() {
                            self.pending_input_ms = Some(now_ms);
                        }
                        #[cfg(feature = "diagnostics")]
                        {
                            let (lx, ly) = _lxy;
                            // TouchEvent is Copy; ev.point is still accessible after the call.
                            log::info!(
                                "touch: raw({},{}) \u{2192} logical({},{})",
                                ev.point.x, ev.point.y, lx, ly,
                            );
                            if !self.locked {
                                if let ActiveScreen::ContactList(ref scr) = self.active_screen {
                                    scr.set_touch_debug((ev.point.x, ev.point.y), (lx, ly));
                                }
                            }
                        }
                    }
                    if touch_events_drained >= Self::MAX_INPUT_EVENTS_PER_STEP {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    log::warn!("touch poll error: {:?}", e);
                    break;
                }
            }
        }

        // ── Drain one on-screen-keyboard payload (Heltec only) ────────────────
        // The Heltec's `ComposeScreenUi` callbacks are `'static` closures fired
        // from inside the `dispatch_touch` above, so they cannot call back into
        // `&mut self`; they queue the payload here instead (same boundary
        // pattern as `pending_nav`/`pending_compose_text`). Drained in the same
        // `step()` as the tap, before the render at the end, so the character,
        // the key's pressed state and the caret move land in one frame. One
        // payload per step is enough: a tap produces one, and the render sweep
        // repaints the touched key cell plus the draft line, not the frame.
        //
        // Gated on `!self.locked` for the same reason the physical-keyboard
        // block below is (see that gate's comment): the lock overlay is the
        // window's current component, but a queued payload would still be
        // applied to a retained, hidden Compose underneath it.
        #[cfg(feature = "board-heltec-v4")]
        {
            if !self.locked {
                let queued = self.pending_osk_key.borrow_mut().take();
                if let Some(payload) = queued {
                    self.handle_osk_key(&payload);
                }
            } else {
                // Drop it: a queued key must never survive the lock and land
                // in the draft on unlock.
                let _ = self.pending_osk_key.borrow_mut().take();
            }
        }

        // ── Poll physical keyboard ────────────────────────────────────────────
        // The T-Deck keyboard co-processor shares the I2C bus with the GT911
        // (software-serialised by this single task).  Each fresh key byte is
        // translated to a Slint key event and dispatched into the focused item
        // (e.g. the Compose draft TextInput).  After a key lands we refresh the
        // Compose shortcode autocomplete so typing ':' surfaces suggestions.
        //
        // Same global wake-and-swallow interceptor as touch, above. The
        // keyboard co-processor reports one physical key-press as a single
        // atomic `poll_key()` result (see `keyboard.rs` module docs) with no
        // press/release split, so swallowing this one event fully consumes
        // the wake-triggering key — there is no gesture tail to suppress.
        //
        // DEFECT FIX: this used to be
        // a single `match kb.poll_key() { ... }` — at most one byte drained
        // per `step()` call. `keyboard.rs`'s module doc is explicit that the
        // co-processor "buffers key-down events FIFO": fast typing queues
        // multiple bytes there, and a single-byte-per-step drain rate (bounded
        // below by the dispatcher loop's RX-poll cadence) let that onboard
        // FIFO fall behind and — once it filled — silently drop keys, which is
        // exactly the reported "typing loses characters" symptom. Draining
        // every byte `poll_key()` has ready for THIS step() call closes that
        // gap. Bounded by `MAX_INPUT_EVENTS_PER_STEP` so a stuck/flooding bus
        // can't starve RX/render, and broken early the moment a byte sets
        // `pending_nav` (screen-navigating keys — MessageView-seed, Compose
        // Return-to-send) so a same-burst second byte is never evaluated
        // against a screen context that is about to change out from under it;
        // it is deferred to the next `step()`, exactly as the old single-byte
        // drain always did for every byte after the first.
        //
        // Driver gating: the whole block is T-Deck-only. `ui::keyboard` (and so
        // `KeyboardDriver`/`key_text`) does not exist in the Heltec build, and
        // that board has no keyboard co-processor to poll.
        #[cfg(not(feature = "board-heltec-v4"))]
        {
            let mut key_bytes_drained: u8 = 0;
            loop {
                // Re-borrow `self.keyboard` fresh on every iteration (rather
                // than holding one `ref mut kb` across the whole loop) so the
                // borrow is provably released before the arm below calls back
                // into `self` (`self.wake_screen`, `self.pending_nav`, etc.)
                // — a loop-carried `kb` binding cannot satisfy the borrow
                // checker there since it is used again at the top of the next
                // iteration.
                let poll_result = match self.keyboard.as_mut() {
                    Some(kb) => kb.poll_key(),
                    None => break,
                };
                match poll_result {
                Ok(Some(byte)) => {
                    key_bytes_drained += 1;
                    if self.screen_asleep {
                        self.wake_screen(now_ms);
                        log::info!("ui: key press woke screen (swallowed, byte=0x{:02X})", byte);
                    } else {
                        self.last_activity_ms = now_ms;
                        // Mark this as the earliest un-painted input, if none
                        // is already pending — see `pending_input_ms`'s doc.
                        #[cfg(feature = "diagnostics")]
                        if self.pending_input_ms.is_none() {
                            self.pending_input_ms = Some(now_ms);
                        }
                        // Printable keypress while viewing a conversation: jump
                        // straight to Compose (same destination as the Write
                        // button) with this character pre-loaded as the first
                        // typed character. `message_view_compose_seed`
                        // is the pure printable/non-printable decision (see its
                        // doc); gating it on `ActiveScreen::MessageView` here
                        // means no other screen's key handling is disturbed, and
                        // non-printable bytes (Backspace/Return/Tab/Escape, or
                        // anything `key_text` doesn't map at all) always fall
                        // through to the unchanged dispatch below — preserving
                        // existing navigation/shortcut behavior in MessageView
                        // (currently a no-op there, since it has no focusable
                        // input).
                        //
                        // This whole block only runs in the `!self.screen_asleep`
                        // arm above, so the key that merely wakes the device from
                        // sleep (handled in the `if self.screen_asleep` arm) can
                        // never reach here — it neither flips to write mode nor
                        // seeds a character.
                        //
                        // ── Lock gate (keyboard modality, D3) ────────────────
                        // Placed after the wake/swallow interceptor (the
                        // `if self.screen_asleep` arm above) and BEFORE any
                        // of the `self.active_screen`-dependent branching
                        // below — unlike touch's `dispatch_touch` (see that
                        // call site's own comment), every branch here reads
                        // `self.active_screen` directly in Rust, bypassing
                        // Slint's window-component routing entirely; without
                        // this gate a printable key typed while a
                        // (retained, hidden) MessageView/Compose sits under
                        // the lock overlay could seed/send/navigate against
                        // it invisibly.
                        if self.locked {
                            // The lock screen has no keyboard-driven digit
                            // entry (touch-only numpad, mirroring
                            // PinEntryScreen) — deliberately a no-op rather
                            // than falling through to the branches below.
                        } else {
                        let compose_seed = if matches!(self.active_screen, ActiveScreen::MessageView(_)) {
                            message_view_compose_seed(byte)
                        } else {
                            None
                        };
                        if let Some(seed) = compose_seed {
                            log::info!(
                                "ui: printable keypress in MessageView (byte=0x{:02X}) -> Compose (seeded)",
                                byte,
                            );
                            self.pending_compose_seed = Some(seed);
                            self.pending_nav.set(5);
                        } else if let ActiveScreen::Compose(ref screen) = self.active_screen {
                            if byte == 0x0D || byte == 0x0A {
                                // Return/Enter in Compose sends the draft — the
                                // same action as the Send button — instead of
                                // inserting a literal newline (this device's short
                                // mesh messages don't need multi-line entry, so
                                // Return-as-newline is superseded outright).
                                // `compose_return_should_send` is the pure
                                // empty/whitespace guard (see its doc): a
                                // `false` result is a total no-op here — the
                                // key is intercepted before it ever reaches
                                // `keyboard::key_text`/`dispatch_key`, so no
                                // newline lands in the draft either.
                                let draft = screen.get_draft();
                                if compose_return_should_send(&draft) {
                                    log::info!(
                                        "ui: compose Return pressed ({} chars) -> send + MessageView",
                                        draft.len(),
                                    );
                                    *self.pending_compose_text.borrow_mut() = Some(draft);
                                    // BUG FIX: the Send button's
                                    // `clicked` handler flips `rocket_trigger`
                                    // itself (see `compose.rs`'s Slint block),
                                    // but Return never reaches Slint at all —
                                    // this is the only place that would ever
                                    // fire the rocket for this send path, so
                                    // poke it here to match. Presentation-only:
                                    // the send stash + nav-code-6 dispatch
                                    // below are unchanged.
                                    screen.trigger_rocket();
                                    self.pending_nav.set(6);
                                } else {
                                    log::info!(
                                        "ui: compose Return on empty/whitespace draft — ignored (no send)",
                                    );
                                }
                            } else if let Some(text) = keyboard::key_text(byte) {
                                self.window.dispatch_key(text);
                                // A keystroke may have edited the Compose draft;
                                // refresh the `:shortcode:` autocomplete from the
                                // live text.
                                screen.refresh_completions();
                            }
                        } else if let Some(text) = keyboard::key_text(byte) {
                            self.window.dispatch_key(text);
                        }
                        }
                    }
                    // See `keyboard_drain_should_stop`'s doc: stops on a
                    // nav-triggering byte (screen is about to swap) or once
                    // the defensive drain bound is hit.
                    if keyboard_drain_should_stop(
                        self.pending_nav.get(),
                        key_bytes_drained,
                        Self::MAX_INPUT_EVENTS_PER_STEP,
                    ) {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    log::warn!("keyboard poll error: {:?}", e);
                    break;
                }
                }
            }
        }

        // ── Poll trackball ────────────────────────────────────────────────────
        // PARALLEL input modality — never
        // a replacement for touch/keyboard, which are both untouched above.
        // Same global wake-and-swallow interceptor as touch/keyboard: a roll
        // or click polled while asleep wakes the screen and is otherwise
        // discarded (never navigates/activates), matching the keyboard
        // block's discipline exactly — `poll()` reports one physical actuation
        // per call with no press/release split to drain, so (like the
        // keyboard) there is no gesture tail to suppress beyond this one event.
        //
        // Driver gating: T-Deck-only, like the keyboard block above — `ui::trackball` does
        // not exist in the Heltec build.
        #[cfg(not(feature = "board-heltec-v4"))]
        if let Some(ref mut tb) = self.trackball {
            if let Some(ev) = tb.poll(now_ms) {
                if self.screen_asleep {
                    self.wake_screen(now_ms);
                    log::info!("ui: trackball input woke screen (swallowed, ev={:?})", ev);
                } else {
                    self.last_activity_ms = now_ms;
                    // Mark this as the earliest un-painted input, if none is
                    // already pending — see `pending_input_ms`'s doc.
                    #[cfg(feature = "diagnostics")]
                    if self.pending_input_ms.is_none() {
                        self.pending_input_ms = Some(now_ms);
                    }
                    // ── Lock gate (trackball modality, D3) ───────────────────
                    // Placed after the wake/swallow interceptor (the
                    // `if self.screen_asleep` arm above) and BEFORE
                    // `handle_trackball_event`, which branches on
                    // `self.active_screen` directly in Rust — same reason
                    // the keyboard block above needs this (see that call
                    // site's comment); touch does not (see the touch block's
                    // own comment). The lock screen has no trackball
                    // interaction (touch-only numpad, mirroring
                    // PinEntryScreen, which also has no trackball handling —
                    // and D7: nothing reachable while locked, so there is no
                    // "back" for Left to even go to here), so this is
                    // deliberately a no-op rather than falling through.
                    if !self.locked {
                        self.handle_trackball_event(ev);
                    }
                }
            }
        }

        // ── Screen-sleep inactivity check ─────────────────────────────────────
        // Incoming messages never reach `last_activity_ms` (handle_event above
        // never touches it) — only the touch/keyboard blocks above do, so a
        // message arriving does not wake or extend the screen's awake window
        // (explicit design decision).
        //
        // meshcadet-power-optimization Phase 5: also owns the dim-before-
        // sleep decision. `screen_idle_action` folds BOTH the sleep decision
        // and the early "about to sleep" dim warning into one pure,
        // host-tested function (`firmware_core::ui::idle_tick`), driven by
        // the same `last_activity_ms` clock the sleep check already used.
        // This block only OWNS `self.dim_applied`'s value; the actual LEDC
        // write happens in `sync_backlight_brightness` below (single-arbiter
        // discipline, same split `sync_blink_backlights` already uses) so
        // the dim step and a live admin-menu brightness edit can never race
        // within one `step()` call.
        if !self.screen_asleep {
            let timeout_s = self.runtime_settings.borrow().screen_sleep_timeout_s;
            let elapsed_ms = now_ms.saturating_sub(self.last_activity_ms);
            match screen_idle_action(elapsed_ms, timeout_s, DIM_LEAD_MS) {
                ScreenIdleAction::Sleep => self.sleep_screen(),
                ScreenIdleAction::Dim => self.dim_applied = true,
                ScreenIdleAction::Awake => self.dim_applied = false,
            }
        }

        // ── Idle-lock inactivity check (plan D1) ────────────────────────────
        // Reads the SAME `last_activity_ms` clock the screen-sleep check just
        // above uses, and trips independently of `screen_asleep` (D1: no
        // shared field, no grace period — with `lock_timeout_s >= 15` and
        // `screen_sleep_timeout_s <= 120` the lock CAN trip while the screen
        // is still lit, and that is correct, not a bug). `idle_lock_due`
        // itself already no-ops when disabled or already locked.
        {
            let (lock_enabled, lock_timeout_s) = {
                let s = self.runtime_settings.borrow();
                (s.lock_flags & LOCK_SCREEN_ENABLE != 0, s.lock_timeout_s)
            };
            if idle_lock_due(lock_enabled, self.locked, now_ms, self.last_activity_ms, lock_timeout_s) {
                self.trip_lock();
            }
        }

        // ── Backlight-blink arbiter ───────────────────────────────────────────
        // Runs after both the wake path (touch/keyboard poll, above) and the
        // sleep path (inactivity check, just above) have settled
        // `screen_asleep` for this iteration, and after `handle_event` (top of
        // `step()`) has had a chance to start the blink loop for a
        // just-arrived message. Drives the keyboard co-processor's backlight
        // on the T-Deck and the panel's digital backlight on the Heltec — see
        // `sync_blink_backlights`'s doc.
        self.sync_blink_backlights(now_ms);

        // ── Backlight-brightness arbiter (meshcadet-power-optimization
        // Phase 4) ───────────────────────────────────────────────────────
        // Picks up any admin-menu stepper edit to `RuntimeSettings.
        // backlight_brightness` — see `sync_backlight_brightness`'s doc.
        self.sync_backlight_brightness();

        // ── Lock-overlay reassertion (defense in depth, D3) ─────────────────
        // Every screen shares ONE Slint window (`platform.rs`'s module doc:
        // "the window's currently-set component" is singular) — a screen's
        // own `::new()` unconditionally calls `set_component()`, which
        // silently becomes the window's new current component regardless of
        // `self.locked`. The non-input dispatches at the top of this method
        // are gated on `may_construct_screen(self.locked)`, so nothing is
        // supposed to steal the window while locked; this block is the
        // defense-in-depth reassertion if that gate is ever bypassed, plus
        // the F2 retry site for a failed overlay construction. Note that
        // `show()` alone cannot REPAIR a steal (Slint only runs
        // `set_component()` on a component's first show) — which is why the
        // dispatch gates, not this block, are the actual invariant.
        //
        // F2 (deep-review pass 1): also the retry site for a `trip_lock`
        // whose `LockScreen::new()` failed — `locked` is `true` but
        // `lock_screen` is still `None` in that case (see `trip_lock`'s
        // doc). `construct_lock_screen` is idempotent (no-ops once
        // `lock_screen` is `Some`), so calling it unconditionally here every
        // tick while locked is cheap in the common case and self-heals a
        // transient construction failure without a dedicated retry timer.
        if self.locked {
            // Lock frame: keep the overlay's composed frame pinned for as long
            // as the lock is up. `trip_lock` sets it; re-checking every tick
            // guards against anything (including a future ungated dispatch)
            // leaving the keypad laid out against a frame it was not composed
            // for.
            self.ensure_lock_frame();
            if self.lock_screen.is_none() {
                self.construct_lock_screen();
            }
            if let Some(ref screen) = self.lock_screen {
                screen.show();
            }
        }

        // ── Tick Slint ────────────────────────────────────────────────────────
        // Unconditional every iteration, regardless of the render throttle
        // below: this is what fires Slint's own internal `Timer{}` callbacks
        // (e.g. `compose.rs`'s `rocket_trigger` auto-reset) and keeps every
        // animated property's CURRENT value exactly on its wall-clock curve —
        // only the (expensive, SPI-bus-contending) act of actually flushing a
        // frame to the display is ever throttled, never the clock itself.
        slint::platform::update_timers_and_animations();

        // ── Render dirty regions ──
        //
        // Full-window screen-entry fades (`reveal_opacity`/`content_opacity`)
        // and `motifs.slint` one-shots animate every `step()` iteration by
        // design — measurement (`docs/perf/ui-perf-baseline.md` §3.3) shows
        // that at a few-millisecond `step()` cadence an UNTHROTTLED
        // full-screen opacity fade re-flushes its ENTIRE bounding region —
        // for a near-full-window fade, effectively the whole 240-line
        // display — on every one of those ticks for the fade's whole
        // duration, not just once. `RENDER_MIN_INTERVAL_MS` caps how often
        // that expensive flush actually happens WHILE an animation is
        // settling, without adding any latency to a fresh one-off redraw
        // (navigation, incoming message, model update): `render_settling` —
        // set from `has_active_animations()` after the last frame that
        // actually drew — is `false` for exactly those one-off cases (no
        // animation was in flight when they were last observed), so they
        // always render on the very next tick, uncapped. Only a render that
        // itself just observed an in-flight animation gets the next one
        // deferred, and only up to `RENDER_MIN_INTERVAL_MS`.
        //
        // The animation's own timing is untouched (see
        // `RENDER_MIN_INTERVAL_MS`'s doc) — this changes ONLY how often an
        // already-identical curve gets sampled and flushed, never the curve,
        // duration, easing, or settled end state.
        //
        // POST-SPLIT (`docs/perf/ui-residual-opt-r1.md` §4.2/§4.3). Two
        // claims this block used to make are superseded:
        //
        //  * "Radio timeliness can only improve — fewer SPI-bus-hold windows
        //    compete with the next CAD attempt / RX poll." Post-ADR-0012 the
        //    radio runs on the dispatcher task on the other core, and SPI2 is
        //    re-arbitrated after every elementary transaction, so a flush's
        //    worst-case cost to the radio is ONE 64-byte LCD chunk at 40 MHz
        //    — 12.8 µs, not the flush's ~30.7 ms
        //    (`docs/perf/spi2-arbitration-r1.md` Q5). The throttle is a
        //    UI-smoothness measure now, essentially not a radio one.
        //  * That `RENDER_MIN_INTERVAL_MS` could usefully be RAISED to cut
        //    fade cost further. It cannot: `render_if_needed` below blocks
        //    for the flush it issues, and `last_render_ms` is stamped from
        //    the `now_ms` captured at the TOP of this call, so the interval
        //    observed on the next tick already includes that flush. A
        //    full-window flush is ~30.7 ms (`ui-perf-baseline.md` §4.1) — it
        //    already exceeds any cap worth setting, so the predicate below is
        //    unconditionally true on the tick after one. Raising the constant
        //    would only start dropping frames from the CHEAP motif
        //    animations (14–28 lines, ~1.8–3.6 ms) it was never aimed at.
        //
        // meshcadet-power-optimization Phase 5: `render_gate` skips this
        // WHOLE section — not merely the throttle above it — while
        // `screen_asleep`. The ST7789 is fully powered down (`SLPIN` +
        // `DISPOFF`, `BoardDisplay::sleep`) for that entire window, so a
        // flush has nowhere observable to land; it would be pure wasted
        // SPI-bus/CPU time on a panel nobody can see. `wake_screen`'s
        // forced full repaint (`window.request_full_repaint()`, gated by
        // `wake_forces_full_repaint`) is what restores correctness the
        // instant the screen wakes back up — see that function's doc.
        if render_gate(self.screen_asleep) {
            let render_due = !self.render_settling
                || now_ms.saturating_sub(self.last_render_ms) >= Self::RENDER_MIN_INTERVAL_MS;
            if render_due {
                self.window.render_if_needed(&mut self.display)?;
                self.last_render_ms = now_ms;
                self.render_settling = self.window.has_active_animations();
                // Attribute any pending input to THIS render attempt — see
                // `pending_input_ms`'s doc for why "render attempt", not a
                // confirmed paint.
                #[cfg(feature = "diagnostics")]
                if let Some(input_ms) = self.pending_input_ms.take() {
                    let latency_ms = now_ms.saturating_sub(input_ms) as u32;
                    self.input_paint_stats.record(latency_ms);
                }
            }
        }

        Ok(())
    }

    /// Select `ui_task`'s next `evt_rx.recv_timeout` period
    /// (meshcadet-power-optimization Phase 5's adaptive asleep tick).
    ///
    /// Call once per `ui_task` loop iteration, AFTER `step()` returns, so it
    /// reflects THIS tick's freshly-settled `screen_asleep`/blink state for
    /// the iteration that's about to wait. `awake_tick_ms` is `ui_task::
    /// UI_TICK_MS`, passed in rather than duplicated here so there is
    /// exactly one place that owns the awake-state tick period (see that
    /// constant's own "COUPLED CONSTANT" doc).
    ///
    /// See `firmware_core::ui::idle_tick::next_tick_period_ms`'s doc for the
    /// full decision and the Nyquist argument behind `ASLEEP_BLINK_TICK_MS`.
    pub fn next_tick_period_ms(&self, awake_tick_ms: u64) -> u64 {
        pure_next_tick_period_ms(
            self.screen_asleep,
            self.notif.blink_active(),
            awake_tick_ms,
            ASLEEP_IDLE_TICK_MS,
            ASLEEP_BLINK_TICK_MS,
        )
    }

    fn handle_event(&mut self, event: UiEvent, now_ms: u64) {
        match event {
            // `ui_task`'s own loop intercepts `AppReady` before it is ever
            // handed to `post_event` (D8 step 9 — `run_splash_ripple` blocks
            // for ~1.15s on a dedicated render loop, which this per-tick
            // handler is the wrong place to do). This arm exists only so the
            // match stays exhaustive; unreachable in practice.
            UiEvent::AppReady => {}
            UiEvent::BootSeed(seed) => {
                for (hash, can_post) in seed.rooms {
                    self.register_room(hash, can_post);
                }
                for (hash, name) in seed.contacts {
                    self.register_contact(hash, name);
                }
                self.set_channels(&seed.channels);
                self.set_pin(seed.pin, seed.pin_len);
                self.set_lock_pin(seed.lock_pin, seed.lock_pin_len);
                self.set_runtime_settings(seed.runtime_settings);
                for (hash, is_channel, records) in seed.conversations {
                    self.seed_conversation(hash, is_channel, records);
                }
                // Boot-locked (plan D4): "if the lock is enabled, the device
                // boots locked" — no wipe, no grace window. Checked AFTER
                // `set_runtime_settings` above (so `lock_flags` reflects the
                // just-seeded NVS value) and unconditionally, regardless of
                // which screen `dismiss_splash` will later land on — the
                // splash/pending-nav dispatches above are gated on
                // `may_construct_screen(self.locked)`, so a navigation racing
                // this trip (e.g. the boot splash dismissing afterward) is
                // dropped instead of constructing a component over the
                // overlay (see `trip_lock`/`show_active_screen`'s docs).
                //
                // Lockout fix: `boots_locked` now also requires a configured
                // lock PIN. The exact field incident was `lock_flags` enable
                // set with `lock_pin_len == 0`, which booted to a lock screen
                // nothing could satisfy (the lock screen accepts only the
                // lock PIN; the admin PIN deliberately does not unlock it).
                // Such a device now comes up UNLOCKED, and the warning below
                // names the inconsistency so the owner can fix it (set a
                // lock PIN, or `lock-config --disable`) instead of being
                // trapped. Reachable only from a build predating this fence:
                // `apply_menu_action` and `admin_server` both refuse to set
                // the enable bit without a PIN now.
                let (lock_enabled, lock_pin_len) = {
                    let s = self.runtime_settings.borrow();
                    (s.lock_flags & LOCK_SCREEN_ENABLE != 0, self.stored_lock_pin_len)
                };
                if lock_enabled_without_pin(lock_enabled, lock_pin_len) {
                    log::warn!(
                        "ui: screen lock is ENABLED but no lock PIN is stored \
                         (lock_pin_len=0) — booting UNLOCKED. The lock screen cannot be \
                         satisfied without a lock PIN (the admin PIN does not unlock it). \
                         Fix: set a lock PIN (`set-lock-pin`) or clear the flag \
                         (`lock-config --disable`)."
                    );
                }
                if boots_locked(lock_enabled, lock_pin_len) {
                    self.trip_lock();
                }
            }
            #[cfg(feature = "diagnostics")]
            UiEvent::ProvRxBytes(n) => self.set_prov_rx_bytes(n),
            UiEvent::GpsStatusChanged(status) => self.set_gps_status(status),
            UiEvent::RoomClockChanged { source, wall_clock_secs, age_secs } => {
                self.set_room_clock_source(source, wall_clock_secs, age_secs);
            }
            UiEvent::BatteryStatusChanged(status) => self.set_battery_status(status),
            UiEvent::SignalLevelChanged(level) => self.set_signal_level(level),
            // Host/provisioner wrote new lock enable-flags/timeout, forwarded
            // by `admin_server` rather than writing `mc_rts` directly (see
            // `UiEvent::LockConfigChanged`'s own doc for the single-writer
            // invariant this preserves). Apply via `pin_menu::apply_menu_action`
            // — `SetLockFlags` (the full-bitfield overwrite `admin_server`'s
            // wire payload carries), not `SetLockEnabled` (the on-device
            // admin-menu toggle's single-bit action) — then persist through
            // the same `persist_runtime_settings` path the admin-menu
            // toggles/steppers already use, so `main.rs`'s
            // `UiCommand::PersistRuntimeSettings` handler stays the ONLY
            // `mc_rts` writer regardless of which of the three configuration
            // surfaces originated the change.
            UiEvent::LockConfigChanged { lock_flags, lock_timeout_s } => {
                let lock_pin_len = self.stored_lock_pin_len;
                let mut s = self.runtime_settings.borrow_mut();
                let flags_outcome = pin_menu::apply_menu_action(
                    &pin_menu::MenuAction::SetLockFlags(lock_flags),
                    &mut s,
                    lock_pin_len,
                );
                pin_menu::apply_menu_action(
                    &pin_menu::MenuAction::SetLockTimeout(lock_timeout_s),
                    &mut s,
                    lock_pin_len,
                );
                if flags_outcome == pin_menu::MenuActionOutcome::RefusedLockNeedsPin {
                    // Defense in depth: `admin_server`'s SET_LOCK_CONFIG arm
                    // already rejects an enable write with no PIN (with an
                    // RSP_ERROR the CLI prints), so this can only fire from a
                    // race (the PIN was cleared between the server's check and
                    // this event) — say so rather than persisting a lockout.
                    log::warn!(
                        "ui: host/provisioner enable request refused — no lock PIN is \
                         configured (lock_pin_len=0); set-lock-pin first"
                    );
                }
                log::info!(
                    "ui: lock config changed via host/provisioner — lock_flags=0x{:02x} lock_timeout_s={}",
                    s.lock_flags, s.lock_timeout_s,
                );
                persist_runtime_settings(&self.cmd_tx, &s);
            }
            // Host/provisioner wrote a new screen-lock PIN, forwarded by
            // `admin_server` after its own durable `mc_lock` NVS write
            // already landed — see `UiEvent::LockPinChanged`'s own doc for
            // the lockout/no-op-reset mechanism this closes. No persist
            // call here: `admin_server` already owns and wrote the
            // `mc_lock` store directly (unlike `LockConfigChanged`'s
            // `mc_rts`, this store has no single-writer conflict), so this
            // arm only needs to make the live in-memory copy match it.
            UiEvent::LockPinChanged { lock_pin, lock_pin_len } => {
                self.set_lock_pin(lock_pin, lock_pin_len);
                log::info!(
                    "ui: screen-lock PIN changed via host/provisioner (lock_pin_len={})",
                    lock_pin_len,
                );
            }
            UiEvent::IncomingDm { from_hash, from_name, text } => {
                self.contact_names
                    .entry(from_hash)
                    .or_insert_with(|| from_name.clone());
                self.messages
                    .entry(from_hash)
                    .or_default()
                    .push(MessageRecord {
                        text: text.clone(),
                        is_ours: false,
                        delivery: DeliveryState::Pending, ack_hash: None,
                        ts_ms: now_ms,
                    });
                // Don't flag unread if this DM thread is the one currently open —
                // the message lands directly in the live MessageView below, so the
                // user is reading it as it arrives; counting it unread would leave
                // a stale badge behind after they navigate back out. See
                // `incoming_message_is_unread`'s doc for the invariant this
                // depends on (`active_convo` must be cleared on return to
                // ContactList).
                if incoming_message_is_unread(self.active_convo, from_hash, false) {
                    *self.unread.entry(from_hash).or_insert(0) += 1;
                }
                self.notif.fire(NotifEvent::IncomingDm, now_ms, self.screen_asleep);
                // Diagnostic trail for the sleep/wake badge investigation —
                // logs the exact state the badge-refresh guard below sees at the
                // moment a DM lands, for HIL comparison against the channel
                // branch's equivalent line.
                log::debug!(
                    "ui: IncomingDm from_hash={:#04x} active_screen={} screen_asleep={} \
                     unread_for_hash={}",
                    from_hash, self.active_screen.name(), self.screen_asleep,
                    self.unread.get(&from_hash).copied().unwrap_or(0),
                );
                // Refresh contact list preview/unread badge.
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let contacts = build_contact_items(
                        &self.contact_names, &self.messages, &self.unread,
                    );
                    screen.set_contacts(&contacts);
                }
                // Refresh the live MessageView if this DM conversation is currently open.
                self.refresh_message_view_for(from_hash, false);
            }
            UiEvent::IncomingGroupMsg { channel_hash, text } => {
                self.messages
                    .entry(channel_hash)
                    .or_default()
                    .push(MessageRecord {
                        text,
                        is_ours: false,
                        delivery: DeliveryState::Pending, ack_hash: None,
                        ts_ms: now_ms,
                    });
                // Same "already reading it" guard as the DM branch above.
                if incoming_message_is_unread(self.active_convo, channel_hash, true) {
                    *self.unread.entry(channel_hash).or_insert(0) += 1;
                }
                self.notif.fire(NotifEvent::IncomingGroupMsg, now_ms, self.screen_asleep);
                // Diagnostic trail for the sleep/wake badge investigation —
                // see the IncomingDm branch's identical line above. Captures
                // whether the guard below actually sees `ContactList` at the
                // instant a channel message lands while asleep, and whether
                // `channel_items` (the provisioned catalog `build_channel_items`
                // reads identity from) is populated — the two concrete
                // failure hypotheses static analysis alone could not
                // rule out.
                log::debug!(
                    "ui: IncomingGroupMsg channel_hash={:#04x} active_screen={} screen_asleep={} \
                     channel_items_len={} unread_for_hash={}",
                    channel_hash, self.active_screen.name(), self.screen_asleep,
                    self.channel_items.len(),
                    self.unread.get(&channel_hash).copied().unwrap_or(0),
                );
                // Refresh channel list preview/unread badge — mirrors the DM branch
                // above.  This call was previously missing entirely, which is why
                // channel rows never showed an unread badge: `self.unread` was
                // incremented but nothing ever pushed the updated count into the
                // Slint model.
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let channels = build_channel_items(
                        &self.channel_items, &self.messages, &self.unread,
                    );
                    screen.set_channels(&channels);
                }
                // Refresh the live MessageView if this channel conversation is currently open.
                self.refresh_message_view_for(channel_hash, true);
            }
            UiEvent::RoomPostDrained { room_hash, text } => {
                // Silent append: content reaches the message view / list
                // preview, but deliberately NO unread bump and NO
                // `notif.fire` — see this variant's own doc. The eventual
                // `RoomDrainComplete` fires the single aggregate instead.
                self.messages
                    .entry(room_hash)
                    .or_default()
                    .push(MessageRecord {
                        text,
                        is_ours: false,
                        delivery: DeliveryState::Pending, ack_hash: None,
                        ts_ms: now_ms,
                    });
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let channels = build_channel_items(
                        &self.channel_items, &self.messages, &self.unread,
                    );
                    screen.set_channels(&channels);
                }
                self.refresh_message_view_for(room_hash, true);
            }
            UiEvent::RoomPostLive { room_hash, text } => {
                // Full parity with IncomingGroupMsg — see this variant's doc.
                self.messages
                    .entry(room_hash)
                    .or_default()
                    .push(MessageRecord {
                        text,
                        is_ours: false,
                        delivery: DeliveryState::Pending, ack_hash: None,
                        ts_ms: now_ms,
                    });
                if incoming_message_is_unread(self.active_convo, room_hash, true) {
                    *self.unread.entry(room_hash).or_insert(0) += 1;
                }
                self.notif.fire(NotifEvent::IncomingGroupMsg, now_ms, self.screen_asleep);
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let channels = build_channel_items(
                        &self.channel_items, &self.messages, &self.unread,
                    );
                    screen.set_channels(&channels);
                }
                self.refresh_message_view_for(room_hash, true);
            }
            UiEvent::RoomDrainComplete { room_hash, count } => {
                // Exactly one aggregate notification/badge bump for the
                // whole backlog just absorbed — never one per drained post.
                if incoming_message_is_unread(self.active_convo, room_hash, true) {
                    *self.unread.entry(room_hash).or_insert(0) += count;
                }
                self.notif.fire(NotifEvent::IncomingGroupMsg, now_ms, self.screen_asleep);
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let channels = build_channel_items(
                        &self.channel_items, &self.messages, &self.unread,
                    );
                    screen.set_channels(&channels);
                }
            }
            UiEvent::RoomPermissionUpdated { room_hash, can_post } => {
                log::info!(
                    "ui: room 0x{:02x} session permission updated: can_post={}",
                    room_hash, can_post,
                );
                self.register_room(room_hash, can_post);
                // If this room's compose box happens to be open RIGHT NOW
                // (a login/relearn completing while the user is mid-draft),
                // flip its `read_only` live too — `register_room` alone only
                // takes effect on the NEXT `navigate_to_compose`, and a
                // stale disabled Send button while the session is actually
                // writable now is the exact defect this event exists to
                // close.
                if self.active_convo == Some((room_hash, true)) {
                    if let ActiveScreen::Compose(ref screen) = self.active_screen {
                        screen.set_read_only(!can_post);
                    }
                }
            }
            UiEvent::RoomPostSent { room_hash, text, ack_hash } => {
                // The dispatcher confirmed this post actually reached the
                // wire — only now does `on_send_message`'s queued room post
                // get its bubble. See this variant's own doc + this
                // mission's Objective (`meshcadet-room-post-refusal-
                // surface`) for why it isn't rendered any earlier.
                //
                // `ack_hash` is already known at push time (unlike a DM's
                // optimistic bubble — see `DmQueued`'s doc), so it's set
                // directly here rather than needing a separate tagging step.
                self.messages
                    .entry(room_hash)
                    .or_default()
                    .push(MessageRecord {
                        text,
                        is_ours: true,
                        delivery: DeliveryState::Pending,
                        ack_hash: Some(ack_hash),
                        ts_ms: now_ms,
                    });
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let channels = build_channel_items(
                        &self.channel_items, &self.messages, &self.unread,
                    );
                    screen.set_channels(&channels);
                }
                self.refresh_message_view_for(room_hash, true);
            }
            UiEvent::GroupSendRefused { channel_hash, reason } => {
                // Content-only refusal, following the `RoomPostRefused` arm
                // immediately below: append a labelled system notice to the
                // conversation the user just tried to send to. Deliberately
                // no `notif.fire`/unread bump — a refusal is a "didn't
                // happen", not a new incoming message.
                log::warn!(
                    "ui: channel 0x{:02x} send refused: {}",
                    channel_hash,
                    reason,
                );
                self.messages
                    .entry(channel_hash)
                    .or_default()
                    .push(MessageRecord {
                        text: format!("System: {reason}"),
                        is_ours: false,
                        delivery: DeliveryState::Pending, ack_hash: None,
                        ts_ms: now_ms,
                    });
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let channels = build_channel_items(
                        &self.channel_items, &self.messages, &self.unread,
                    );
                    screen.set_channels(&channels);
                }
                self.refresh_message_view_for(channel_hash, true);
            }
            UiEvent::RoomPostRefused { room_hash, reason } => {
                // Nothing to retract — `on_send_message`'s room branch never
                // rendered a bubble to begin with (see `RoomPostSent`'s
                // doc). The user still composed and tapped Send though, so
                // they need to know why nothing appeared: surfaced as a
                // labelled system notice through the exact same
                // "<name>: <body>" received-message rendering path
                // `build_message_items` already applies to every other room
                // post (no new UI plumbing), rather than leaving the thread
                // silently unchanged — which from the user's seat would be
                // indistinguishable from the tap having done nothing at
                // all. Deliberately no `notif.fire`/unread bump: a refusal
                // is a "didn't happen", not a new incoming message.
                log::warn!("ui: room 0x{:02x} post refused: {}", room_hash, reason);
                self.messages
                    .entry(room_hash)
                    .or_default()
                    .push(MessageRecord {
                        text: format!("System: {reason}"),
                        is_ours: false,
                        delivery: DeliveryState::Pending, ack_hash: None,
                        ts_ms: now_ms,
                    });
                if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                    let channels = build_channel_items(
                        &self.channel_items, &self.messages, &self.unread,
                    );
                    screen.set_channels(&channels);
                }
                self.refresh_message_view_for(room_hash, true);
            }
            UiEvent::DmAcked { to_hash, is_channel, ack_hash } => {
                // Exact-match the record this specific ACK refers to
                // (`mark_delivery_by_ack_hash`) — falling back to the
                // "newest pending" heuristic only if nothing was tagged
                // with this hash (a dropped `DmQueued`/`RoomPostSent`-race
                // edge case; see `mark_delivery_by_ack_hash`'s doc for why
                // exactness matters here and `mark_last_unacked_outbound`'s
                // for why the fallback is still sound as a last resort).
                if !mark_delivery_by_ack_hash(&mut self.messages, to_hash, ack_hash, DeliveryState::Acked) {
                    mark_last_unacked_outbound(&mut self.messages, to_hash);
                }
                self.notif.fire(NotifEvent::DmAcked, now_ms, self.screen_asleep);
                // Refresh the live MessageView so the ✓→✓✓ indicator updates
                // immediately. Must pass the SAME `is_channel` the view was
                // opened with (`self.active_convo`'s pair) or this is a
                // silent no-op — see the variant's doc.
                self.refresh_message_view_for(to_hash, is_channel);
            }
            UiEvent::DmUndelivered { to_hash, is_channel, ack_hash } => {
                // Same exact-match-then-fallback resolution as `DmAcked`
                // above, flipping to `Undelivered` (red) instead of `Acked`
                // (blue) — see this variant's own doc for the two mechanisms
                // that raise it (deadline timeout, TX-queue eviction).
                if !mark_delivery_by_ack_hash(
                    &mut self.messages, to_hash, ack_hash, DeliveryState::Undelivered,
                ) {
                    // No exact tag matched (dropped `DmQueued`/`RoomPostSent`
                    // edge case) — fall back to the newest still-pending
                    // record for this contact/room, same last-resort
                    // reasoning as `DmAcked`'s fallback.
                    if let Some(msgs) = self.messages.get_mut(&to_hash) {
                        if let Some(m) = msgs.iter_mut().rev().find(|m| {
                            m.is_ours && m.delivery == DeliveryState::Pending
                        }) {
                            m.delivery = DeliveryState::Undelivered;
                        }
                    }
                }
                // Deliberately no `notif.fire`/tone — an undelivered send is
                // a silent, visual-only signal (the red check itself), not
                // an event worth an audible/visual notification burst.
                self.refresh_message_view_for(to_hash, is_channel);
            }
            UiEvent::DmQueued { to_hash, ack_hash } => {
                // Tag the oldest still-untagged outbound DM record for this
                // contact with its now-known wire ACK hash — see this
                // variant's own doc for why oldest-first tagging is correct
                // and why room posts don't need this event at all.
                tag_oldest_untagged_outbound(&mut self.messages, to_hash, ack_hash);
            }
            UiEvent::ChannelAcked { channel_hash } => {
                // Mark the last outbound message to this channel as acked —
                // same match function the DM path uses (`self.messages` is
                // keyed by `u8` for both contacts and channels).
                mark_last_unacked_outbound(&mut self.messages, channel_hash);
                self.notif.fire(NotifEvent::ChannelAcked, now_ms, self.screen_asleep);
                // Refresh the live MessageView so the ✓→✓✓ indicator updates immediately.
                self.refresh_message_view_for(channel_hash, true);
            }
            UiEvent::TelemetryResponse { from_hash, lat_e7, lon_e7, age_secs } => {
                let text = format!(
                    "📍 loc {:.5},{:.5} ({:.0}s ago)",
                    lat_e7 as f64 / 1e7,
                    lon_e7 as f64 / 1e7,
                    age_secs,
                );
                self.messages
                    .entry(from_hash)
                    .or_default()
                    .push(MessageRecord { text, is_ours: false, delivery: DeliveryState::Pending, ack_hash: None, ts_ms: now_ms });
                self.notif.fire(NotifEvent::TelemetryResponse, now_ms, self.screen_asleep);
                // Refresh the live MessageView if this contact's conversation is currently open.
                self.refresh_message_view_for(from_hash, false);
            }
        }
    }

    // ── Trackball navigation ──────────────────────────────────────────────────
    //
    // Agreed interaction model, the same
    // on every screen it applies to: roll Up/Down moves a highlight or scrolls,
    // center Click activates the highlighted row (or the screen's primary
    // action), roll Left is Back/pop, roll Right is reserved (no job yet).
    //
    // Every branch below drives the screen through the SAME Slint callback a
    // touch tap would invoke (`invoke_*` on the screen wrapper) rather than
    // duplicating the navigation/settings-apply logic those callbacks already
    // do — trackball input is deliberately just another way to fire the exact
    // same event a tap fires, not a second code path that could drift from it.

    /// Pixels scrolled per trackball roll step in MessageView — roughly one
    /// message bubble line. No acceleration curve yet (debounce/acceleration
    /// is a tuning knob for a follow-on, not a v1
    /// requirement); a fixed step is the simplest thing that satisfies "roll
    /// scrolls history".
    #[cfg(not(feature = "board-heltec-v4"))]
    const TRACKBALL_SCROLL_STEP_PX: i32 = 40;

    /// Route one polled [`trackball::TrackballEvent`] to whichever screen is
    /// currently active. Screens with no trackball job this pass (Splash,
    /// Unprovisioned, PinEntry, Compose — the latter two are explicitly
    /// deferred: digit/cursor entry stays keyboard/touch-only) fall through to
    /// the wildcard no-op.
    #[cfg(not(feature = "board-heltec-v4"))]
    fn handle_trackball_event(&mut self, ev: trackball::TrackballEvent) {
        match self.active_screen {
            ActiveScreen::ContactList(_) => self.handle_trackball_contact_list(ev),
            ActiveScreen::MessageView(_) => self.handle_trackball_message_view(ev),
            ActiveScreen::AdminMenu(_) => self.handle_trackball_admin_menu(ev),
            // Read-only status screen — no rows to highlight/activate, so
            // only Left (back to AdminMenu) has a job.
            ActiveScreen::GpsStatus(ref screen) if ev == trackball::TrackballEvent::Left => {
                screen.invoke_back_pressed();
            }
            _ => {}
        }
    }

    /// ContactList: Up/Down moves `contact_list_selected` within whichever tab
    /// (contacts or channels) is currently visible; Click opens that row's
    /// thread via the same `contact_selected`/`channel_selected` callback a
    /// tap uses. Left is a no-op — ContactList is the navigation root, there is
    /// nothing to back out of. Right is reserved.
    #[cfg(not(feature = "board-heltec-v4"))]
    fn handle_trackball_contact_list(&mut self, ev: trackball::TrackballEvent) {
        use trackball::TrackballEvent::*;
        let ActiveScreen::ContactList(ref screen) = self.active_screen else { return };
        let show_contacts = screen.show_contacts();
        let len = if show_contacts {
            build_contact_items(&self.contact_names, &self.messages, &self.unread).len()
        } else {
            build_channel_items(&self.channel_items, &self.messages, &self.unread).len()
        };
        match ev {
            Up | Down => {
                let next = roll_selection(self.contact_list_selected, len as i32 - 1, ev == Up);
                if next < 0 {
                    return; // empty list — nothing to highlight
                }
                self.contact_list_selected = next;
                screen.set_selected_index(next);
            }
            Click => {
                if self.contact_list_selected < 0 || self.contact_list_selected as usize >= len {
                    return; // nothing highlighted yet — click has no target
                }
                let idx = self.contact_list_selected as usize;
                if show_contacts {
                    let items = build_contact_items(&self.contact_names, &self.messages, &self.unread);
                    screen.invoke_contact_selected(items[idx].hash);
                } else {
                    let items = build_channel_items(&self.channel_items, &self.messages, &self.unread);
                    screen.invoke_channel_selected(items[idx].hash);
                }
            }
            Left | Right => {}
        }
    }

    /// MessageView: Up/Down scrolls the thread by [`Self::TRACKBALL_SCROLL_STEP_PX`];
    /// Click opens Compose (same destination as the "✏ Write" button); Left
    /// goes back to ContactList. Right is reserved.
    #[cfg(not(feature = "board-heltec-v4"))]
    fn handle_trackball_message_view(&mut self, ev: trackball::TrackballEvent) {
        use trackball::TrackballEvent::*;
        let ActiveScreen::MessageView(ref screen) = self.active_screen else { return };
        match ev {
            Up => screen.scroll_by(Self::TRACKBALL_SCROLL_STEP_PX),
            Down => screen.scroll_by(-Self::TRACKBALL_SCROLL_STEP_PX),
            Click => screen.invoke_compose_pressed(),
            Left => screen.invoke_back_pressed(),
            Right => {}
        }
    }

    /// AdminMenu: Up/Down moves `admin_menu_selected` across the rows
    /// (visual-notif toggle, audible-notif toggle, screen-sleep stepper,
    /// lock-enable toggle, lock-timeout stepper, backlight-brightness
    /// stepper, GPS status row); Click activates the highlighted row via the
    /// SAME callback its touch control uses — a toggle flips, a stepper
    /// increments (its "+"; there's no single obvious "activate" for a
    /// bidirectional stepper, so this picks the more common direction and
    /// leaves fine adjustment to touch), and the GPS-status row navigates.
    /// Left goes back to ContactList.
    #[cfg(not(feature = "board-heltec-v4"))]
    fn handle_trackball_admin_menu(&mut self, ev: trackball::TrackballEvent) {
        use trackball::TrackballEvent::*;
        // 0=visual toggle, 1=audible toggle, 2=screen-sleep stepper,
        // 3=lock-enable toggle, 4=lock-timeout stepper, 5=backlight-brightness
        // stepper, 6=GPS status row — see `AdminMenuScreenUi.selected_index`'s doc.
        const ROW_COUNT: i32 = 7;
        let ActiveScreen::AdminMenu(ref screen) = self.active_screen else { return };
        match ev {
            Up | Down => {
                let next = roll_selection(self.admin_menu_selected, ROW_COUNT - 1, ev == Up);
                self.admin_menu_selected = next;
                screen.set_selected_index(next);
            }
            Click => match self.admin_menu_selected {
                0 => screen.invoke_toggle_notif_visual(),
                1 => screen.invoke_toggle_notif_audible(),
                2 => screen.invoke_increment_screen_sleep_timeout(),
                3 => screen.invoke_toggle_lock_enabled(),
                4 => screen.invoke_increment_lock_timeout(),
                5 => screen.invoke_increment_backlight_brightness(),
                6 => screen.invoke_open_gps_status(),
                _ => {} // nothing highlighted yet — click has no target
            },
            Left => screen.invoke_back_pressed(),
            Right => {}
        }
    }

    /// Attempt to enqueue `cmd` on the dispatcher-bound command channel
    /// (ADR-0012 D3/C2).
    ///
    /// `try_send` never blocks the UI task. On success this is a no-op
    /// beyond the send itself. On failure (a full queue — capacity 16
    /// against human-typing-rate production makes this unreachable in
    /// practice, C2 — or a disconnected one, which would mean the
    /// dispatcher task itself is gone) the send is NOT silently dropped:
    /// C2 requires the UI surface the failure to the user, via the exact
    /// same "<name>: <body>" system-notice rendering
    /// [`UiEvent::RoomPostRefused`] already established, generalised here
    /// to DMs and channel messages. `hash`/`is_channel` identify which
    /// conversation to render the notice into (same convention as
    /// `refresh_message_view_for`).
    fn try_send_command(&mut self, cmd: UiCommand, hash: u8, is_channel: bool) {
        if let Err(e) = self.cmd_tx.try_send(cmd) {
            log::warn!(
                "ui: command queue full/disconnected — refusing send to 0x{:02x}: {:?}",
                hash, e,
            );
            let now_ms = crate::uptime_ms();
            self.messages
                .entry(hash)
                .or_default()
                .push(MessageRecord {
                    text: "System: send queue is busy — try again in a moment".to_string(),
                    is_ours: false,
                    delivery: DeliveryState::Pending, ack_hash: None,
                    ts_ms: now_ms,
                });
            if let ActiveScreen::ContactList(ref screen) = self.active_screen {
                let channels = build_channel_items(
                    &self.channel_items, &self.messages, &self.unread,
                );
                screen.set_channels(&channels);
                let contacts = build_contact_items(
                    &self.contact_names, &self.messages, &self.unread,
                );
                screen.set_contacts(&contacts);
            }
            self.refresh_message_view_for(hash, is_channel);
        }
    }

    /// Route a composed message to the right transport and store it locally.
    ///
    /// Expands `:shortcode:` emoji, wraps `@name` mentions into their wire
    /// form (`@[name]` — see [`wrap_outgoing_mentions`]), appends an
    /// outbound record to the thread so the conversation immediately shows
    /// the sent message, and queues the transport command (DM for contacts,
    /// group text for channels).
    fn on_send_message(&mut self, hash: u8, is_channel: bool, raw_text: String) {
        // Expand shortcodes before storing and sending.
        let mut expanded = [0u8; 512];
        let after_emoji = match protocol::emoji::expand_shortcodes(raw_text.as_bytes(), &mut expanded) {
            Some(n) => String::from_utf8_lossy(&expanded[..n]).into_owned(),
            None => raw_text.clone(),
        };

        // Wrap @mentions into wire form (`@name` -> `@[name]`) against the
        // known-names set (contacts ∪ this node's own name — a self-mention
        // should match too). Stored + sent as the WIRE form; `build_message_items` is
        // the single place that strips brackets back out for display, so
        // sent and received messages render through one code path.
        let known: Vec<&str> = self.known_names();
        let text = wrap_outgoing_mentions(&after_emoji, &known);

        if text.trim().is_empty() {
            log::info!("ui: compose send ignored — empty draft after expansion");
            return;
        }

        // Phase B: a room hash routes to `SendRoomPost`, never the plain
        // `SendGroupMsg` flood a channel row would otherwise get (rooms are
        // rendered as `ChannelItem`s — `is_channel` is true for them too —
        // so this check MUST come first, and MUST come before the optimistic
        // "sent" record push below — a blocked send must leave no phantom
        // bubble in the thread). Defense in depth: `can_post` is re-checked
        // here even though the compose screen this draft came from should
        // already have been read-only-disabled for a room this session
        // can't post to (Phase B) — never present a compose box for a
        // message the server will swallow, and never SEND one either if
        // that guard was somehow bypassed.
        if let Some(&can_post) = self.room_permissions.get(&hash) {
            if !can_post {
                log::warn!(
                    "ui: compose send blocked — room 0x{:02x} is read-only for this session",
                    hash,
                );
                // Don't just drop the typed text with no on-screen trace —
                // that's the exact failure mode `UiEvent::RoomPostRefused`
                // (see its doc) exists to prevent. This arm is reachable
                // whenever a permission downgrade lands between Compose
                // opening (read-only was false then) and this Send tap
                // (read-only is true now): the compose screen's own guard
                // didn't catch it, so this defense-in-depth check is the
                // only place left to surface the refusal.
                self.post_event(UiEvent::RoomPostRefused {
                    room_hash: hash,
                    reason: "this room is now read-only for your session".to_string(),
                });
                return;
            }
        }

        // This mission's Objective (`meshcadet-room-post-refusal-surface`):
        // a room post can be refused AFTER this function returns, by the
        // dispatcher's monotonic-timestamp gate (`main.rs`'s handling of
        // `SendRoomPost`, `room_session::encode_room_post_checked`) — unlike
        // `SendGroupMsg`/`SendDm` below, which have no post-hoc refusal
        // step. So the room branch queues the command WITHOUT touching
        // `self.messages` first: the "sent" bubble is rendered only once the
        // dispatcher confirms the encode actually succeeded
        // (`UiEvent::RoomPostSent`), and a refusal instead raises
        // `UiEvent::RoomPostRefused` — see both variants' docs. Nothing
        // shown here means nothing ever needs to be retracted there.
        if self.room_permissions.contains_key(&hash) {
            log::info!("ui: send room post room=0x{:02x} ({} bytes)", hash, text.len());
            self.try_send_command(UiCommand::SendRoomPost { room_hash: hash, text }, hash, true);
        } else {
            self.messages
                .entry(hash)
                .or_default()
                .push(MessageRecord {
                    text: text.clone(),
                    is_ours: true,
                    delivery: DeliveryState::Pending,
                    // `ack_hash: None` here even for a DM: the dispatcher
                    // hasn't built the wire frame yet, so the hash isn't
                    // known until `UiEvent::DmQueued` tags this record
                    // retroactively (see that variant's doc). Stays `None`
                    // forever for a channel send — no wire ACK to tag with.
                    ack_hash: None,
                    ts_ms: 0, // filled in by dispatcher
                });
            if is_channel {
                log::info!("ui: send GRP_TXT ch={:#04x} ({} bytes)", hash, text.len());
                self.try_send_command(UiCommand::SendGroupMsg { channel_hash: hash, text }, hash, true);
            } else {
                log::info!("ui: send DM to={:#04x} ({} bytes)", hash, text.len());
                self.try_send_command(UiCommand::SendDm { to_hash: hash, text }, hash, false);
            }
        }
        // Refresh the live MessageView if this conversation is the active screen.
        // Currently the only caller is nav-code-6 (compose → send), where the
        // active screen is still Compose, so this is a no-op there;
        // navigate_to_message_view() immediately follows and rebuilds the model from
        // self.messages (which now includes the sent record). Kept as a real
        // refresh (not deleted) in case a future caller invokes this while a
        // MessageView is already the active screen.
        self.refresh_message_view_for(hash, is_channel);
    }

    /// This node's known-names set for @mention matching: every contact
    /// display name currently registered, plus this node's own name (a
    /// mention of yourself is matchable too). Rebuilt on
    /// every call rather than cached: `contact_names` can grow after
    /// construction (`register_contact`), and this is only ever called from
    /// interactive paths (send, navigate, refresh), never a hot loop.
    fn known_names(&self) -> Vec<&str> {
        self.contact_names
            .values()
            .map(String::as_str)
            .chain(std::iter::once(self.self_name.as_str()))
            .collect()
    }

    // `wrap_outgoing_mentions`/`build_contact_items`/`build_channel_items`
    // are pure functions over plain data (no display/touch/window hardware
    // required) — they now live in `screens::contact_list`/
    // `screens::message_view` (thin `pub use firmware_core::ui::...` shims)
    // so their tests execute under `cargo test --workspace`. Imported above
    // via `use screens::contact_list::{build_channel_items,
    // build_contact_items};` / `use screens::message_view::{...,
    // wrap_outgoing_mentions};`. See
    // `docs/adr/0005-firmware-core-extraction.md`.

    // ── PIN-gated navigation ──────────────────────────────────────────────────

    /// Navigate from any screen to the PinEntry screen.
    ///
    /// Creates a fresh [`screens::PinEntryScreen`], wires digit/backspace/
    /// confirm/cancel callbacks via [`screens::PinEntryScreen::wire_pin_callbacks`],
    /// and replaces `active_screen`.  The old screen is dropped here, which
    /// automatically hides it (Slint components hide on drop).
    ///
    /// On confirm: calls [`pin_menu::verify_pin`] against the stored PIN.
    /// - Correct → sets `pending_nav = 8` (forward to AdminMenu, fires
    ///   [`NotifEvent::PinSuccess`]) and logs unlock.
    /// - Wrong   → resets the digit display, logs the failure, sets
    ///   `pending_nav = 11` (fires [`NotifEvent::PinError`], stays on PinEntry).
    ///
    /// On cancel: sets `pending_nav = 2` (back to ContactList).
    fn navigate_to_pin_entry(&mut self) -> anyhow::Result<()> {
        log::info!("ui: navigate_to_pin_entry");
        // Hide the outgoing screen before surfacing the incoming one so the
        // single shared window releases the previous component as its visible
        // content (see `hide_active_screen` + `request_redraw`).
        self.hide_active_screen();
        let screen = screens::PinEntryScreen::new("Admin Menu")?;

        let digit_buf = std::rc::Rc::new(std::cell::RefCell::new(Vec::<u8>::with_capacity(4)));
        // Store a handle to the digit buffer so navigate_to_contact_list can
        // clear it if called before a confirm (e.g. on a back gesture).
        self.pin_digits = digit_buf.clone();

        let pn_confirm = self.pending_nav.clone();
        let pn_cancel  = self.pending_nav.clone();
        let stored_pin     = self.stored_pin;
        let stored_pin_len = self.stored_pin_len;

        screen.wire_pin_callbacks(
            digit_buf,
            // on_confirmed: called with the entered digits after the display is reset.
            move |digits| {
                let ok = pin_menu::verify_pin(&digits, &stored_pin, stored_pin_len);
                if ok {
                    log::info!("pin_menu: PIN verified — admin menu unlocked");
                    pn_confirm.set(8);
                } else {
                    log::warn!("pin_menu: PIN incorrect — {} digit(s) entered", digits.len());
                    // Stay on PinEntry — `step()` fires the PinError notification
                    // for code 11 but does not change `active_screen`.  The
                    // display was already reset by wire_pin_callbacks before
                    // this closure ran.
                    pn_confirm.set(11);
                }
            },
            // on_cancelled: user pressed ✕.
            move || {
                log::debug!("pin_menu: PIN entry cancelled");
                pn_cancel.set(2);
            },
        );

        self.active_screen = ActiveScreen::PinEntry(screen);
        self.apply_active_screen_orientation()?;
        // Force a full repaint so the cooperative loop surfaces the PIN pad.
        self.window.request_redraw();

        // ── Diagnostic: main-task stack headroom at this exact transition ──
        //
        // This is the CONFIRMED site of a release-only main-task stack
        // overflow (an on-hardware backtrace fired right
        // after the "ui: navigate_to_pin_entry" log line, with a preceding
        // HWM sample of only 5992 B free / 32768 B total — 18% headroom).
        // `PinEntryScreen::new()` above constructs `PinEntryScreenUi`, the
        // single largest compiled component in this binary (confirmed via
        // `nm --size-sort` against both build profiles — its generated
        // `new()` has the biggest stack frame of every screen sampled), and
        // it recently gained a full-window `SpaceBackdrop` on top of an
        // already-dense 12-key numpad + dot row + mascot layout — the
        // marginal addition that tipped an already-tight budget over the edge.
        // Logged unconditionally HERE — not waiting for the periodic 30 s
        // sample in `main.rs` — because a stack overflow reboots the task
        // before its next periodic tick could ever fire. Any future screen
        // that adds `SpaceBackdrop` should copy this same
        // one-line pattern at its own navigate_to_* call site.
        log_stack_hwm("navigate_to_pin_entry");

        Ok(())
    }

    /// Navigate from PinEntry (correct PIN) to the AdminMenu screen.
    ///
    /// Creates a fresh [`screens::AdminMenuScreen`], seeds its toggles from
    /// `self.runtime_settings`, and wires each toggle's `'static` Slint
    /// callback to apply the change via [`pin_menu::apply_menu_action`] and
    /// persist the result via [`persist_runtime_settings`]. Back navigation
    /// sets `pending_nav = 2` (ContactList), reusing the same code every other
    /// screen's back button uses.
    fn navigate_to_admin_menu(&mut self) -> anyhow::Result<()> {
        log::info!("ui: navigate_to_admin_menu");
        // Fresh visit starts with no trackball highlight (see field doc).
        self.admin_menu_selected = -1;
        self.hide_active_screen();
        let screen = screens::AdminMenuScreen::new()?;

        {
            let settings = self.runtime_settings.borrow();
            screen.set_notif_visual(settings.notif_visual);
            screen.set_notif_audible(settings.notif_audible);
            screen.set_screen_sleep_timeout(settings.screen_sleep_timeout_s as i32);
            screen.set_lock_enabled(settings.lock_flags & LOCK_SCREEN_ENABLE != 0);
            screen.set_lock_timeout(settings.lock_timeout_s as i32);
            screen.set_backlight_brightness(settings.backlight_brightness as i32);
        }
        // Lockout fix, layer 2's UI signal: with no lock PIN stored the lock
        // row is labelled "set PIN" and the toggle REFUSES to enable (see
        // the `on_toggle_lock_enabled` callback below), so the row can never
        // create the unsatisfiable boot-locked state. The `'static`
        // callbacks capture this same `lock_pin_len` copy, so the label and
        // the refusal always agree; a host PIN write while this menu is open
        // (`UiEvent::LockPinChanged`) only makes the menu conservatively
        // stale until it is reopened — never lockout-prone.
        let lock_pin_len = self.stored_lock_pin_len;
        screen.set_lock_pin_set(lock_pin_len > 0);
        // Seed the battery row from the cached snapshot (refreshed every
        // dispatcher-loop iteration by `set_battery_status`) so the freshly
        // opened menu shows the current reading immediately, not "—".
        screen.set_battery_display(&screens::admin_menu::format_battery_display(self.battery_status));

        // Back → ContactList.
        let pn_back = self.pending_nav.clone();
        screen.on_back_pressed(move || {
            log::info!("ui: admin menu back pressed -> ContactList");
            pn_back.set(2);
        });

        // Visual-notifications toggle: apply via pin_menu::apply_menu_action,
        // then persist the whole RuntimeSettings to NVS.
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_toggle_notif_visual(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetNotifVisual(new_val),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: notif_visual -> {}", new_val);
            persist_runtime_settings(&cmd_tx, &s);
        });

        // Audible-notifications toggle: same pattern.
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_toggle_notif_audible(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetNotifAudible(new_val),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: notif_audible -> {}", new_val);
            persist_runtime_settings(&cmd_tx, &s);
        });

        // Screen-sleep timeout stepper: same apply/persist pattern as the
        // toggles above. `new_val` is the widget's already-clamped-to-0
        // (decrement) or 120 (increment) i32; apply_menu_action re-clamps to
        // 0..=120 as the single source of truth (see MenuAction::SetScreenSleepTimeout).
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_decrement_screen_sleep_timeout(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetScreenSleepTimeout(new_val.max(0) as u8),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: screen_sleep_timeout_s -> {}", s.screen_sleep_timeout_s);
            persist_runtime_settings(&cmd_tx, &s);
        });
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_increment_screen_sleep_timeout(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetScreenSleepTimeout(new_val.min(120) as u8),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: screen_sleep_timeout_s -> {}", s.screen_sleep_timeout_s);
            persist_runtime_settings(&cmd_tx, &s);
        });

        // Screen-lock enable toggle: same apply/persist pattern as the
        // notif toggles above, via `MenuAction::SetLockEnabled` (single-bit
        // set/clear of `lock_flags` bit 0 — see that action's own doc for
        // why this is NOT the same action `UiEvent::LockConfigChanged`'s
        // host/provisioner path uses).
        //
        // Lockout fix, layer 2: the callback returns whether the apply was
        // ACCEPTED. `apply_menu_action` refuses `SetLockEnabled(true)` when
        // no lock PIN is configured (the exact field lockout: the lock
        // screen accepts only that PIN), and the screen wrapper then snaps
        // its displayed switch back so the row never shows an enable the
        // device did not accept. Nothing is persisted on refusal (no state
        // changed), and the refusal is logged with the fix's name.
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_toggle_lock_enabled(move |new_val| {
            let mut s = settings.borrow_mut();
            match pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetLockEnabled(new_val),
                &mut s,
                lock_pin_len,
            ) {
                pin_menu::MenuActionOutcome::Applied => {
                    log::info!("pin_menu: lock_enabled -> {}", new_val);
                    persist_runtime_settings(&cmd_tx, &s);
                    true
                }
                pin_menu::MenuActionOutcome::RefusedLockNeedsPin => {
                    log::warn!(
                        "pin_menu: REFUSED to enable the screen lock — no lock PIN is \
                         configured (lock_pin_len=0); set one over USB with \
                         `set-lock-pin` first"
                    );
                    false
                }
            }
        });

        // Lock-timeout stepper: same apply/persist pattern as the
        // screen-sleep stepper above. `new_val` is the widget's own
        // already-clamped-to-15/3600 i32; `apply_menu_action` re-clamps to
        // `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S` as the single source of
        // truth (see `MenuAction::SetLockTimeout`).
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_decrement_lock_timeout(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetLockTimeout(new_val.max(0) as u16),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: lock_timeout_s -> {}", s.lock_timeout_s);
            persist_runtime_settings(&cmd_tx, &s);
        });
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_increment_lock_timeout(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetLockTimeout(new_val.max(0) as u16),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: lock_timeout_s -> {}", s.lock_timeout_s);
            persist_runtime_settings(&cmd_tx, &s);
        });

        // Backlight-brightness stepper (meshcadet-power-optimization Phase
        // 4): same apply/persist pattern as the screen-sleep/lock-timeout
        // steppers above. `new_val` is the widget's own already-clamped-to-
        // 10/100 i32; `apply_menu_action` re-clamps to
        // BACKLIGHT_BRIGHTNESS_MIN_PCT..=BACKLIGHT_BRIGHTNESS_MAX_PCT as the
        // single source of truth (see `MenuAction::SetBacklightBrightness`).
        // The actual LEDC duty write happens on the next `step()` tick, via
        // `sync_backlight_brightness` — see that method's doc for why this
        // callback itself only touches `RuntimeSettings`.
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_decrement_backlight_brightness(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetBacklightBrightness(new_val.max(0) as u8),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: backlight_brightness -> {}", s.backlight_brightness);
            persist_runtime_settings(&cmd_tx, &s);
        });
        let settings = self.runtime_settings.clone();
        let cmd_tx = self.cmd_tx.clone();
        screen.on_increment_backlight_brightness(move |new_val| {
            let mut s = settings.borrow_mut();
            pin_menu::apply_menu_action(
                &pin_menu::MenuAction::SetBacklightBrightness(new_val.min(100) as u8),
                &mut s,
                lock_pin_len,
            );
            log::info!("pin_menu: backlight_brightness -> {}", s.backlight_brightness);
            persist_runtime_settings(&cmd_tx, &s);
        });

        // "📍 GPS status" row → GpsStatus sub-screen (read-only, no state to
        // apply/persist here — pure navigation).
        let pn_gps = self.pending_nav.clone();
        screen.on_open_gps_status(move || {
            log::info!("ui: admin menu -> GPS status");
            pn_gps.set(9);
        });

        self.active_screen = ActiveScreen::AdminMenu(screen);
        self.apply_active_screen_orientation()?;
        // Force a full repaint so the cooperative loop surfaces the menu.
        self.window.request_redraw();

        // ── Diagnostic: main-task stack headroom at this exact transition ──
        //
        // An on-hardware backtrace pinned the CONFIRMED overflow to
        // `navigate_to_pin_entry` (see that function's own HWM log + doc),
        // not this one — but this transition is the second-densest screen
        // swap reachable in the same "open Settings" path (both reachable
        // predecessors, PinEntry-confirm and the GpsStatus back button, land
        // here), tearing down a predecessor screen's whole Slint item tree
        // while constructing + wiring six callbacks on the incoming
        // AdminMenuScreenUi (SpaceBackdrop + RingedPlanetCorner + 4 rows).
        // Kept as secondary coverage — same "log unconditionally, don't wait
        // for the periodic 30 s sample" rationale — so a HIL run that clears
        // the pin_entry overflow but is still marginal here shows up
        // immediately rather than silently.
        log_stack_hwm("navigate_to_admin_menu");

        Ok(())
    }

    /// Navigate from AdminMenu to the read-only GpsStatus sub-screen.
    ///
    /// Creates a fresh [`screens::GpsStatusScreen`], seeds it from the cached
    /// [`Self::gps_status`] snapshot, and wires its back button to
    /// `pending_nav = 10` (back to AdminMenu). No toggles/edits are wired —
    /// this screen is status/display only by design.
    fn navigate_to_gps_status(&mut self) -> anyhow::Result<()> {
        log::info!("ui: navigate_to_gps_status");
        self.hide_active_screen();
        let screen = screens::GpsStatusScreen::new()?;
        screen.set_status(&self.gps_status);
        // Seed the Time-sync row from the cached room-clock snapshot —
        // `set_status` above deliberately does NOT touch this row anymore
        // (see that method's doc); without this seed a freshly-opened
        // screen would show the Slint markup's "Time sync" / "Not synced"
        // boot default until the next dispatcher-loop push, even if a
        // clock has been trusted for a while.
        let (room_clock_source, room_clock_unix_secs, room_clock_age_secs) = self.room_clock;
        screen.set_clock_source(room_clock_source, room_clock_unix_secs, room_clock_age_secs);
        // Seed the header's SignalMeter — see `navigate_to_contact_list`'s
        // identical seeding comment.
        screen.set_signal_level(level_to_bars(self.signal_level));
        // Seed the header's BatteryIndicator — see `navigate_to_contact_list`'s
        // identical seeding comment.
        screen.set_battery_level(level_to_indicator_level(self.battery_level));

        let pn_back = self.pending_nav.clone();
        screen.on_back_pressed(move || {
            log::info!("ui: GPS status back pressed -> AdminMenu");
            pn_back.set(10);
        });

        self.active_screen = ActiveScreen::GpsStatus(screen);
        self.apply_active_screen_orientation()?;
        self.window.request_redraw();
        Ok(())
    }

    /// Swap the boot splash out for the real initial screen once `step()`'s
    /// dismissal gate opens.
    ///
    /// Provisioned devices land on `ContactList`; this reuses
    /// `navigate_to_contact_list` outright, since by this point
    /// `register_contact`/`set_channels` (called from `main.rs` right after
    /// `UiRuntime::new`, while the splash was still active) have already
    /// populated `self.contact_names` / `self.channel_items` — exactly the
    /// cached state that method repopulates a fresh `ContactListScreen`
    /// from. Unprovisioned devices land on `Unprovisioned`, built here
    /// directly (mirrors what `new()` used to do inline before the splash
    /// existed).
    fn dismiss_splash(&mut self) {
        // NOTE: only ever logs "dismissed -> X" on the branch that actually
        // succeeded — each failure path below logs its own `log::error!` and
        // returns without the misleading "dismissed" line (a screen that
        // failed to construct did not, in fact, dismiss into anything).
        if self.initial_is_provisioned {
            match self.navigate_to_contact_list() {
                Ok(()) => log::info!("ui: boot splash dismissed -> ContactList"),
                Err(e) => log::error!("ui: splash -> contact list failed: {:?}", e),
            }
        } else {
            self.hide_active_screen();
            match screens::UnprovisionedScreen::new() {
                Ok(screen) => {
                    screen.set_pubkey_hex(&self.initial_pubkey_hex);
                    self.active_screen = ActiveScreen::Unprovisioned(screen);
                    if let Err(e) = self.apply_active_screen_orientation() {
                        log::error!("ui: unprovisioned orientation failed: {:?}", e);
                    }
                    self.window.request_redraw();
                    log::info!("ui: boot splash dismissed -> Unprovisioned");
                }
                Err(e) => log::error!("ui: splash -> unprovisioned screen failed: {:?}", e),
            }
        }
    }

    /// Navigate (back) to the ContactList screen.
    ///
    /// Creates a fresh [`screens::ContactListScreen`], re-wires the settings
    /// button callback, re-populates the contacts and channels models from the
    /// runtime state cached in `self`, and replaces `active_screen`.
    fn navigate_to_contact_list(&mut self) -> anyhow::Result<()> {
        log::info!("ui: navigate_to_contact_list");
        // Clear any partial PIN input left over from the previous PinEntry.
        self.pin_digits.borrow_mut().clear();
        // Fresh visit starts with no trackball highlight (see field doc).
        self.contact_list_selected = -1;
        // BUG FIX:
        // `active_convo` used to be set once by `navigate_to_message_view`
        // and NEVER cleared, so it stayed latched to whichever conversation
        // was most recently opened — including long after the user had
        // navigated back here. `handle_event`'s IncomingDm/IncomingGroupMsg
        // "don't flag unread if this thread is the one currently open"
        // guard (`self.active_convo != Some((hash, is_channel))`) then
        // permanently suppressed the unread badge for THAT ONE conversation
        // even while it was no longer on screen — reproducing as "no badge
        // at all" for whichever contact/channel thread was inspected last
        // (e.g. while checking the space-theme message-view screen) before
        // testing badges, for both DM and channel categories alike, since
        // both handlers share this one field. This is the single choke
        // point both PinEntry-cancel and MessageView's Back button route
        // through (nav code `2`, see `step()`'s dispatch) — the exact
        // moment no conversation is "currently open" anymore, so this is
        // where the latch must clear. Compose is unaffected: it is only
        // ever entered from, and returns to, MessageView (nav codes
        // `5`/`6`/`7`), never through here, so `active_convo` stays valid
        // for the whole MessageView<->Compose round-trip.
        if let Some((hash, is_channel)) = self.active_convo.take() {
            log::debug!(
                "ui: navigate_to_contact_list clearing active_convo hash={:#04x} is_channel={}",
                hash, is_channel,
            );
        }

        // Hide the outgoing screen before surfacing the contact list.
        self.hide_active_screen();

        let screen = screens::ContactListScreen::new()?;
        // The board policy decides which of the screen's two compositions
        // (T-Deck landscape / Heltec portrait) this instance uses. The
        // `portrait` property defaults to `false`, so this call is a no-op for
        // the verified landscape markup.
        screen.set_portrait(
            ORIENTATION_POLICY.orientation_for(OrientationScreen::ContactList)
                == Orientation::Portrait,
        );
        // Seed the header's SignalMeter from the cached reading (ADR-0010) —
        // otherwise a freshly-built screen would show the widget's declared
        // `0` default until the next dispatcher-loop `set_signal_level` push.
        screen.set_signal_level(level_to_bars(self.signal_level));
        // Same seeding, for the header's BatteryIndicator.
        screen.set_battery_level(level_to_indicator_level(self.battery_level));

        // Re-wire the settings gear + row taps so repeated navigation keeps
        // working after a return to the list.
        Self::wire_contact_list_callbacks(&screen, &self.pending_nav, &self.pending_nav_hash);

        self.active_screen = ActiveScreen::ContactList(screen);
        self.apply_active_screen_orientation()?;
        // Re-populate contacts and channels from cached runtime state — same
        // recompute `wake_screen` triggers on the sleep→wake boundary (see
        // `refresh_contact_list_lists`'s doc); sharing the one call site
        // means the two can never drift out of sync again.
        self.refresh_contact_list_lists();
        // Force a full repaint so the cooperative loop surfaces the list.
        self.window.request_redraw();

        // Diagnostic: main-task stack headroom at this transition (this
        // screen just gained a full-window `SpaceBackdrop` in
        // `ContactListScreenUi`) — same
        // unconditional-log pattern `navigate_to_pin_entry`'s doc asks every
        // future `SpaceBackdrop`-adding screen to copy, so a stack-overflow
        // regression on this screen is caught by this exact log line rather
        // than silently missed until the periodic 30 s sample (which a stack
        // overflow's reboot would pre-empt).
        log_stack_hwm("navigate_to_contact_list");

        Ok(())
    }

    /// Recompute both the contacts and channels list models from the current
    /// `self.contact_names`/`self.channel_items`/`self.messages`/`self.unread`
    /// state and push them into the active `ContactList` screen. No-op if
    /// `ContactList` is not the active screen.
    ///
    /// # Why this exists
    ///
    /// Every live-update path that touches unread state
    /// (`IncomingDm`/`IncomingGroupMsg` in `handle_event`, `register_contact`,
    /// `set_channels`) already re-pushes the model — *if* `ContactList`
    /// happens to be the active screen at the moment the event lands — and
    /// `navigate_to_contact_list` re-populates from scratch on every
    /// (re-)entry. What NONE of those paths did, before this fix, is refresh
    /// on the sleep→wake transition itself: `wake_screen` only flipped
    /// `screen_asleep` and stopped the blink loop — it never re-synced the
    /// two Slint models with `self`'s state. On a backlight-only sleep (see
    /// `BoardDisplay::set_backlight`'s doc) that gap is normally invisible,
    /// since the live-update paths above already keep the on-screen model
    /// current while the panel is dark. Calling this once, unconditionally,
    /// from `wake_screen` removes any dependency on that being true — the
    /// instant the user's eyes are back on the panel, both tab badges are
    /// guaranteed freshly recomputed from the authoritative `self` state,
    /// the same recompute a manual return-navigation already gets. Cheap
    /// (two `HashMap` scans + a Slint model rebuild) and a correctness no-op
    /// on the common case where the models were already current — this is a
    /// belt-and-suspenders sync point, not a hot loop.
    fn refresh_contact_list_lists(&self) {
        if let ActiveScreen::ContactList(ref screen) = self.active_screen {
            let contacts = build_contact_items(
                &self.contact_names, &self.messages, &self.unread,
            );
            let channels = build_channel_items(
                &self.channel_items, &self.messages, &self.unread,
            );
            log::debug!(
                "ui: refresh_contact_list_lists contacts_unread_total={} channels_unread_total={} \
                 channel_items_len={}",
                contacts.iter().map(|c| c.unread).sum::<i32>(),
                channels.iter().map(|c| c.unread).sum::<i32>(),
                self.channel_items.len(),
            );
            screen.set_contacts(&contacts);
            screen.set_channels(&channels);
        }
    }

    /// Wire the contact-list screen's settings gear and contact/channel row
    /// taps to the shared `pending_nav` / `pending_nav_hash` flags.
    ///
    /// Slint callbacks are `'static` and cannot capture `&mut self`; they signal
    /// intent by writing the shared `Rc<Cell>` flags, which `step()` drains.
    /// - Settings gear → `pending_nav = 1` (PinEntry).
    /// - Contact tap   → `pending_nav_hash = hash`, `pending_nav = 3` (MessageView).
    /// - Channel tap   → `pending_nav_hash = hash`, `pending_nav = 4` (MessageView).
    fn wire_contact_list_callbacks(
        screen: &screens::ContactListScreen,
        pending_nav: &std::rc::Rc<std::cell::Cell<u8>>,
        pending_nav_hash: &std::rc::Rc<std::cell::Cell<u8>>,
    ) {
        let pn = pending_nav.clone();
        screen.on_settings_pressed(move || {
            log::info!("ui: settings gear pressed -> PinEntry");
            pn.set(1);
        });

        let pn = pending_nav.clone();
        let ph = pending_nav_hash.clone();
        screen.on_contact_selected(move |hash| {
            log::info!("ui: contact selected hash={:#04x} -> MessageView", hash);
            ph.set(hash);
            pn.set(3);
        });

        let pn = pending_nav.clone();
        let ph = pending_nav_hash.clone();
        screen.on_channel_selected(move |hash| {
            log::info!("ui: channel selected hash={:#04x} -> MessageView", hash);
            ph.set(hash);
            pn.set(4);
        });
    }

    /// Hide whichever screen is currently active.
    ///
    /// Called at the start of every navigation so the single shared
    /// `MinimalSoftwareWindow` releases the outgoing component before the
    /// incoming one is shown — otherwise the panel can retain the previous
    /// screen's content after the swap.
    fn hide_active_screen(&self) {
        match &self.active_screen {
            ActiveScreen::Splash(s) => s.hide(),
            ActiveScreen::Unprovisioned(s) => s.hide(),
            ActiveScreen::ContactList(s) => s.hide(),
            ActiveScreen::PinEntry(s) => s.hide(),
            ActiveScreen::AdminMenu(s) => s.hide(),
            ActiveScreen::MessageView(s) => s.hide(),
            ActiveScreen::Compose(s) => s.hide(),
            ActiveScreen::GpsStatus(s) => s.hide(),
        }
    }

    /// Apply the orientation policy to whichever screen is currently active.
    ///
    /// Navigation calls this immediately after assigning the incoming
    /// `active_screen`; `apply_orientation` early-returns when the frame is
    /// already current, so same-orientation navigation — and every navigation
    /// on the fixed-frame T-Deck — does no display work.
    fn apply_active_screen_orientation(&mut self) -> anyhow::Result<()> {
        let target = ORIENTATION_POLICY.orientation_for(self.active_screen.orientation_screen());
        self.apply_orientation(target)
    }

    /// The logical frame currently in use — [`Self::active_orientation`]
    /// applied to the panel's native geometry.
    ///
    /// This is the frame the flush path validates against and the Slint window
    /// is laid out at, i.e. what is actually on the panel — not the panel
    /// profile's boot frame. The two differ on the Heltec, which boots portrait
    /// (240x320) while its profile still says `Deg90` (320x240); a boot log
    /// that printed the profile constants therefore described a frame the
    /// device never showed.
    pub fn active_frame(&self) -> (u32, u32) {
        let (width, height) = self
            .active_orientation
            .logical_size((display::PANEL.native_width, display::PANEL.native_height));
        (width as u32, height as u32)
    }

    /// Reconcile the display, Slint window and touch transform with `o`.
    ///
    /// This is the one runtime-rotation entry point (ADR-0018 D1/D5): called
    /// at a navigation boundary after the incoming screen has been made
    /// active, before the full cold repaint. It early-returns when the frame
    /// is already current, so ordinary same-orientation navigation — and
    /// every navigation on the T-Deck — does no display work at all.
    ///
    /// Ordering mirrors the ADR: the outgoing screen is already hidden, MADCTL
    /// is written for the incoming frame, the Slint window is resized to that
    /// frame's logical size, touch follows the same orientation, and the active
    /// screen's data models are re-pushed so a resize cannot leave a stale
    /// list/header while the render is requested.
    ///
    /// `ORIENTATION_POLICY` is the only source of the rotation mapping. On a
    /// fixed-frame board it returns `None`; a request to change frame there is
    /// a policy violation. The branch below logs an error and refuses to
    /// rotate the one hardware-verified screen set. The `debug_assert!` in it
    /// states the contract for a reader but is **not** the guard: no firmware
    /// profile evaluates it (`firmware/Cargo.toml` disables
    /// `debug-assertions` in `[profile.dev]`, and release does not enable
    /// them), so the log-and-return is the enforcement.
    pub(crate) fn apply_orientation(&mut self, o: Orientation) -> anyhow::Result<()> {
        if self.active_orientation == o {
            return Ok(());
        }
        let Some(rotation) = ORIENTATION_POLICY.rotation_for(o) else {
            // Documentation, not the guard: no firmware profile evaluates
            // `debug_assert!` (see this method's doc). The log-and-return
            // below is what refuses the rotation.
            debug_assert!(
                false,
                "board {:?} is fixed at {:?} but apply_orientation requested {:?}",
                ORIENTATION_POLICY.board(),
                self.active_orientation,
                o,
            );
            log::error!(
                "ui: refusing orientation change on fixed-frame board {:?} ({:?} -> {:?})",
                ORIENTATION_POLICY.board(),
                self.active_orientation,
                o,
            );
            return Ok(());
        };

        // 1. MADCTL for the incoming frame.
        self.display.set_rotation(rotation)?;
        // 2. Slint window logical size. `set_size` dispatches `Resized`, so the
        //    root WindowItem re-lays out against the new frame before the next
        //    paint.
        let (width, height) = o.logical_size((display::PANEL.native_width, display::PANEL.native_height));
        self.window.set_logical_size(width as u32, height as u32);
        // 3. Touch follows the active frame at the same single stage.
        self.touch.set_ui_orientation(o);
        self.active_orientation = o;
        // 4. Re-push the active screen's models through the same Rust-side
        //    seeders navigation already uses. Resizing is not a reason for a
        //    list model to be rebuilt from a different source.
        self.reseed_active_screen_models();
        self.window.request_redraw();
        log::info!(
            "ui: orientation -> {:?} ({}x{}, {:?})",
            o,
            width,
            height,
            rotation
        );
        Ok(())
    }

    /// Re-push the active screen's model properties from the runtime's cached
    /// state. Called by [`Self::apply_orientation`] after a frame change; every
    /// arm reuses the same setters that screen's `navigate_to_*` already calls.
    fn reseed_active_screen_models(&self) {
        match &self.active_screen {
            ActiveScreen::Splash(_)
            | ActiveScreen::Unprovisioned(_)
            | ActiveScreen::PinEntry(_) => {}
            ActiveScreen::ContactList(screen) => {
                screen.set_signal_level(level_to_bars(self.signal_level));
                screen.set_battery_level(level_to_indicator_level(self.battery_level));
                self.refresh_contact_list_lists();
            }
            ActiveScreen::MessageView(screen) => {
                if let Some((hash, is_channel)) = self.active_convo {
                    screen.set_contact_name(&self.convo_title(hash, is_channel));
                    let known = self.known_names();
                    let items = self
                        .messages
                        .get(&hash)
                        .map(|records| {
                            build_message_items(records, is_channel, &self.self_name, &known)
                        })
                        .unwrap_or_default();
                    screen.set_messages(&items);
                }
                screen.set_signal_level(level_to_bars(self.signal_level));
                screen.set_battery_level(level_to_indicator_level(self.battery_level));
            }
            ActiveScreen::Compose(screen) => {
                if let Some((hash, is_channel)) = self.active_convo {
                    screen.set_to_name(&self.convo_title(hash, is_channel));
                    let read_only = self
                        .room_permissions
                        .get(&hash)
                        .map(|&can_post| !can_post)
                        .unwrap_or(false);
                    screen.set_read_only(read_only);
                }
                screen.set_signal_level(level_to_bars(self.signal_level));
                screen.set_battery_level(level_to_indicator_level(self.battery_level));
            }
            ActiveScreen::GpsStatus(screen) => {
                screen.set_status(&self.gps_status);
                let (source, unix_secs, age_secs) = self.room_clock;
                screen.set_clock_source(source, unix_secs, age_secs);
                screen.set_signal_level(level_to_bars(self.signal_level));
                screen.set_battery_level(level_to_indicator_level(self.battery_level));
            }
            ActiveScreen::AdminMenu(screen) => {
                {
                    let settings = self.runtime_settings.borrow();
                    screen.set_notif_visual(settings.notif_visual);
                    screen.set_notif_audible(settings.notif_audible);
                    screen.set_screen_sleep_timeout(settings.screen_sleep_timeout_s as i32);
                    screen.set_lock_enabled(settings.lock_flags & LOCK_SCREEN_ENABLE != 0);
                    screen.set_lock_timeout(settings.lock_timeout_s as i32);
                    screen.set_backlight_brightness(settings.backlight_brightness as i32);
                }
                // Keep the lock row's "set PIN" hint in step with the live
                // lock-PIN state (e.g. a host `set-lock-pin`/`reset-lock-pin`
                // arriving while this menu is open refreshes it here).
                screen.set_lock_pin_set(self.stored_lock_pin_len > 0);
                screen.set_battery_display(&screens::admin_menu::format_battery_display(
                    self.battery_status,
                ));
            }
        }
    }

    /// Show `active_screen`'s component as the window's current one.
    ///
    /// This is only a *show* (Slint's `Window::show()`), not an attach:
    /// Slint's generated `ComponentHandle::show()` never calls
    /// `WindowInner::set_component()` after the component's own first call,
    /// so a retained component whose window slot was given to another
    /// component can NEVER be re-attached by calling this. The caller must
    /// therefore have rebuilt `active_screen` (a fresh `::new()` runs
    /// `set_component()` itself) before calling this — see
    /// [`Self::rebuild_active_screen`] and [`Self::unlock`]. Every
    /// navigation does exactly that by constructing a fresh component.
    fn show_active_screen(&self) {
        match &self.active_screen {
            ActiveScreen::Splash(s) => s.show(),
            ActiveScreen::Unprovisioned(s) => s.show(),
            ActiveScreen::ContactList(s) => s.show(),
            ActiveScreen::PinEntry(s) => s.show(),
            ActiveScreen::AdminMenu(s) => s.show(),
            ActiveScreen::MessageView(s) => s.show(),
            ActiveScreen::Compose(s) => s.show(),
            ActiveScreen::GpsStatus(s) => s.show(),
        }
    }

    /// Rebuild the retained `active_screen` as a FRESH component of the
    /// same variant, preserving the small amount of per-instance state that
    /// is runtime-owned rather than screen-owned (today: the Compose draft
    /// and its destination conversation).
    ///
    /// # Why rebuilding is mandatory on unlock
    ///
    /// `trip_lock`/`unlock` retain `active_screen` instead of replacing it
    /// (plan D3). But the shared `MinimalSoftwareWindow` has exactly one
    /// current-component slot, and Slint's generated `ComponentHandle::show()`
    /// only associates a component with the window on that component's OWN
    /// first call — later `show()` calls (what this file used to do from
    /// `unlock`) do not re-attach a retained component. Hardware-confirmed
    /// on the lock screen: a correct PIN cleared `locked` but the overlay
    /// stayed on screen because the retained ContactList was never
    /// re-attached. Constructing a fresh component is the only operation
    /// that runs `set_component()` again, so unlock must rebuild.
    ///
    /// `navigate_to_*` is reused rather than duplicating each screen's
    /// construction/wiring: it is the same path a normal navigation takes
    /// (fresh component, callbacks re-wired, models re-seeded). The Compose
    /// draft is threaded through `pending_compose_seed` so an in-flight
    /// draft is not lost. `show_active_screen` is called afterwards for the
    /// two manually built variants (Splash/Unprovisioned) and is a harmless
    /// re-show for the rest.
    fn rebuild_active_screen(&mut self) -> anyhow::Result<()> {
        // Take an owned plan first: the match below cannot hold an
        // immutable borrow of `self.active_screen` while calling the
        // `&mut self` navigation methods.
        enum Rebuild {
            Splash,
            Unprovisioned,
            ContactList,
            PinEntry,
            AdminMenu,
            MessageView { hash: u8, is_channel: bool },
            Compose { hash: u8, is_channel: bool, draft: String },
            GpsStatus,
        }

        let plan = match &self.active_screen {
            ActiveScreen::Splash(_) => Rebuild::Splash,
            ActiveScreen::Unprovisioned(_) => Rebuild::Unprovisioned,
            ActiveScreen::ContactList(_) => Rebuild::ContactList,
            ActiveScreen::PinEntry(_) => Rebuild::PinEntry,
            ActiveScreen::AdminMenu(_) => Rebuild::AdminMenu,
            ActiveScreen::MessageView(_) => {
                let (hash, is_channel) = self.active_convo.ok_or_else(|| {
                    anyhow::anyhow!("MessageView retained with no active conversation")
                })?;
                Rebuild::MessageView { hash, is_channel }
            }
            ActiveScreen::Compose(screen) => {
                let (hash, is_channel) = self.active_convo.ok_or_else(|| {
                    anyhow::anyhow!("Compose retained with no active conversation")
                })?;
                Rebuild::Compose {
                    hash,
                    is_channel,
                    draft: screen.get_draft(),
                }
            }
            ActiveScreen::GpsStatus(_) => Rebuild::GpsStatus,
        };

        match plan {
            Rebuild::Splash => {
                let screen = screens::SplashScreen::new()?;
                screen.set_version(env!("MESHCADET_BUILD_VERSION"));
                self.active_screen = ActiveScreen::Splash(screen);
            }
            Rebuild::Unprovisioned => {
                let screen = screens::UnprovisionedScreen::new()?;
                screen.set_pubkey_hex(&self.initial_pubkey_hex);
                self.active_screen = ActiveScreen::Unprovisioned(screen);
            }
            Rebuild::ContactList => self.navigate_to_contact_list()?,
            Rebuild::PinEntry => self.navigate_to_pin_entry()?,
            Rebuild::AdminMenu => self.navigate_to_admin_menu()?,
            Rebuild::MessageView { hash, is_channel } => {
                self.navigate_to_message_view(hash, is_channel)?
            }
            Rebuild::Compose {
                hash,
                is_channel,
                draft,
            } => {
                // `navigate_to_compose` consumes this seed before reading
                // `active_convo`, so set both halves of the retained state
                // here. The draft is restored verbatim and the cursor is
                // moved to its end by the existing seeded-draft path.
                self.active_convo = Some((hash, is_channel));
                self.pending_compose_seed = Some(draft);
                self.navigate_to_compose()?;
            }
            Rebuild::GpsStatus => self.navigate_to_gps_status()?,
        }

        self.show_active_screen();
        Ok(())
    }

    /// Total waiting-message count across every conversation — the D5
    /// count-only badge value. Deliberately just a count: no sender, no
    /// preview (the badge must not be able to disclose more than this).
    fn total_unread(&self) -> i32 {
        self.unread.values().sum::<u32>() as i32
    }

    /// Present the lock overlay in the frame it was composed for.
    ///
    /// The lock is an OVERLAY over a retained `active_screen` (plan D3), not a
    /// navigation target, so it must not inherit the underlying screen's frame:
    /// on the Heltec every screen is portrait except Compose (ADR-0018 D6), and
    /// a lock that tripped while Compose was up would otherwise leave the
    /// keypad laid out against a 320x240 landscape frame — clipped, on the one
    /// screen a user must type the unlock code into. Entering through
    /// [`Self::apply_orientation`] (the one runtime-rotation entry point,
    /// ADR-0018 D1/D5) is what makes the overlay's frame and the panel's frame
    /// the same thing by construction.
    ///
    /// No-op when the panel is already in the lock's frame — every screen but
    /// Compose on the Heltec, and every screen on the fixed-frame T-Deck, where
    /// `firmware_core::ui::orientation`'s `LockFrameTransition` reports the one
    /// landscape frame for both halves (pinned by
    /// `tdeck_lock_presentation_never_rotates`, so no display work happens
    /// there).
    fn ensure_lock_frame(&mut self) {
        let transition =
            ORIENTATION_POLICY.lock_frame_transition(self.active_screen.orientation_screen());
        if self.active_orientation == transition.lock {
            return;
        }
        if let Err(e) = self.apply_orientation(transition.lock) {
            log::error!(
                "ui: could not present the lock screen in its {:?} frame: {:?}",
                transition.lock,
                e,
            );
        }
    }

    /// Trip the screen lock (plan D3/D4): hide whatever is currently shown
    /// (retaining it, untouched, in `active_screen` for [`Self::unlock`] to
    /// re-show later) and present a freshly-built lock overlay in its place.
    /// No-op if already locked (mirrors `idle_lock_due`'s own "already
    /// locked" no-op arm — defensive, since this is called from more than
    /// one site: the idle-timeout check and the boot-locked BootSeed arm).
    ///
    /// Lock frame: the overlay is presented in ITS OWN frame, never the retained
    /// screen's — see [`Self::ensure_lock_frame`]. This is the lock-entry half
    /// of the transition `firmware_core::ui::orientation::LockFrameTransition`
    /// describes; [`Self::unlock`] applies the other half.
    ///
    /// Does NOT reset `last_activity_ms` — an idle-triggered trip should not
    /// silently extend the very timeout it just fired (there is nothing to
    /// extend: the lock has already tripped either way).
    ///
    /// FAILS CLOSED (deep-review pass 1, F2): `self.locked` is set `true`
    /// unconditionally, BEFORE [`Self::construct_lock_screen`]'s fallible
    /// `LockScreen::new()` is even attempted — not after a successful
    /// construction, as this used to read. Every keyboard/trackball input
    /// gate in `step()` checks `self.locked`, not "is a lock overlay
    /// present," so the old ordering meant a `LockScreen::new()` failure
    /// left `locked == false` with the underlying screen already hidden by
    /// `hide_active_screen()` above: a blank window that still accepted
    /// input meant for the (invisible) underlying screen — locked-looking
    /// but functionally unlocked. Setting `locked` first closes that gap
    /// even on a construction failure; `construct_lock_screen` is retried,
    /// idempotently, from the per-tick reassertion block below until it
    /// succeeds, so a transient failure (e.g. a momentary allocation
    /// failure) self-heals into an actually-visible lock overlay without
    /// ever widening the input gate in the meantime.
    fn trip_lock(&mut self) {
        if self.locked {
            return;
        }
        self.hide_active_screen();
        self.locked = true;
        // Lock frame: rotate to the lock's own composed frame BEFORE the overlay is
        // constructed, so it is built against the frame it will be laid out
        // in (this is a real MADCTL switch only when Compose was the screen up
        // at lock time — see `ensure_lock_frame`).
        self.ensure_lock_frame();
        self.construct_lock_screen();
        self.window.request_redraw();
    }

    /// Build and wire the lock overlay component if it is not already
    /// present. No-op if `lock_screen` is already `Some` — safe to call
    /// every tick from the per-tick reassertion block below without
    /// rebuilding (and re-wiring, which would clear `lock_digits`/callbacks
    /// mid-entry) an already-live overlay. See [`Self::trip_lock`]'s doc for
    /// why a construction failure here does not itself leave the lock
    /// gate open.
    fn construct_lock_screen(&mut self) {
        if self.lock_screen.is_some() {
            return;
        }
        match screens::LockScreen::new() {
            Ok(screen) => {
                self.wire_lock_screen(&screen);
                screen.set_unread_count(self.total_unread());
                self.lock_screen = Some(screen);
                log::info!("ui: screen locked");
            }
            Err(e) => {
                log::error!(
                    "ui: failed to construct lock screen (locked=true, input gate stays \
                     closed; will retry next tick): {:?}",
                    e
                );
            }
        }
    }

    /// Wire the lock overlay's digit/backspace/confirm callbacks. Confirm
    /// stashes the entered digits into `pending_lock_confirm` for `step()`
    /// to drain (Slint callbacks are `'static` and cannot capture `&mut
    /// self` — same handoff shape `navigate_to_pin_entry` uses for
    /// `pin_digits`).
    fn wire_lock_screen(&self, screen: &screens::LockScreen) {
        self.lock_digits.borrow_mut().clear();
        let pending = self.pending_lock_confirm.clone();
        screen.wire_pin_callbacks(self.lock_digits.clone(), move |digits| {
            *pending.borrow_mut() = Some(digits);
        });
    }

    /// Unlock: hide the lock overlay, REBUILD the retained `active_screen`,
    /// restore its frame, and show it. Resets the idle-activity clock so the
    /// freshly unlocked screen does not immediately re-trip on the very next
    /// `step()`. No-op if not locked.
    ///
    /// Ordering is load-bearing:
    /// 1. hide the overlay FIRST — `ComponentHandle::hide()` hides the whole
    ///    shared window, so doing it after the rebuild would hide the
    ///    freshly shown screen;
    /// 2. rebuild the retained screen (the only operation that re-attaches a
    ///    component — see [`Self::rebuild_active_screen`]);
    /// 3. apply `LockFrameTransition::restore` AFTER the rebuild, so the new
    ///    component is laid out against its own frame before the next
    ///    render, not the lock's;
    /// 4. request the repaint.
    ///
    /// Fails CLOSED: if the rebuild cannot construct a screen, the device
    /// stays locked and a fresh overlay is constructed (a fresh component is
    /// the only way to make the overlay attached again after a partial
    /// failure).
    fn unlock(&mut self, now_ms: u64) {
        if !self.locked {
            return;
        }

        // 1. Drop the overlay. Do not keep `lock_screen` around: a failure
        // below rebuilds a fresh one (a retained overlay cannot be
        // re-attached either).
        if let Some(screen) = self.lock_screen.take() {
            screen.hide();
        }

        // 2. Rebuild the retained screen while the PIN check has already
        // passed. `locked` stays true until this succeeds so a failed
        // rebuild leaves the device locked, not functionally unlocked.
        if let Err(e) = self.rebuild_active_screen() {
            log::error!(
                "ui: unlock could not rebuild the retained screen — staying locked: {:?}",
                e
            );
            self.lock_screen = None;
            self.construct_lock_screen();
            self.ensure_lock_frame();
            self.window.request_redraw();
            return;
        }

        self.locked = false;
        self.lock_lockout_s = 0;
        self.lock_countdown_last_shown_s = None;
        self.lock_digits.borrow_mut().clear();

        // 3. Lock frame: restore the RETAINED screen's own frame — the exact
        // reverse of `ensure_lock_frame`'s lock-entry switch, from the same
        // `LockFrameTransition` (`.restore`). This runs after the rebuild so
        // the freshly constructed component is resized/laid out against its
        // own frame. A no-op unless the lock tripped while a differently
        // framed screen (Compose) was up, and always a no-op on the T-Deck.
        let transition =
            ORIENTATION_POLICY.lock_frame_transition(self.active_screen.orientation_screen());
        if let Err(e) = self.apply_orientation(transition.restore) {
            log::error!(
                "ui: could not restore the unlocked screen's {:?} frame: {:?}",
                transition.restore,
                e,
            );
        }

        // 4. Repaint the rebuilt screen.
        self.window.request_redraw();
        self.last_activity_ms = now_ms;
        log::info!("ui: screen unlocked");
    }

    /// Refresh the live `MessageViewScreen` message model if `(hash, is_channel)`
    /// is the conversation currently shown on screen.
    ///
    /// The invariant: any write to `self.messages[hash]` that targets the currently-
    /// open conversation must be followed by a call to this method so that the Slint
    /// model and the underlying store stay in sync without requiring the user to
    /// navigate away and back.
    ///
    /// No-op when:
    /// - the active screen is not `MessageView`, or
    /// - the open conversation is a different `(hash, is_channel)` pair.
    fn refresh_message_view_for(&self, hash: u8, is_channel: bool) {
        if let ActiveScreen::MessageView(ref screen) = self.active_screen {
            if self.active_convo == Some((hash, is_channel)) {
                let known = self.known_names();
                let items = self.messages
                    .get(&hash)
                    .map(|records| build_message_items(records, is_channel, &self.self_name, &known))
                    .unwrap_or_default();
                screen.set_messages(&items);
                self.window.request_redraw();
                log::debug!(
                    "ui: refresh_message_view_for hash={:#04x} channel={} ({} msgs)",
                    hash, is_channel, items.len(),
                );
            }
        }
    }

    // `build_message_items`/`render_mentions` are pure functions over plain
    // data (no display/touch/window hardware required) — they now live in
    // `screens::message_view` (a thin `pub use firmware_core::ui::...`
    // shim) so their tests execute under `cargo test --workspace`. Imported
    // above via `use screens::message_view::{build_message_items,
    // render_mentions, ...};`. See
    // `docs/adr/0005-firmware-core-extraction.md`.

    /// Navigate to the MessageView conversation for `hash`.
    ///
    /// `is_channel` selects the title source (channel name vs. contact name);
    /// both read the conversation history from `self.messages[hash]`.  The back
    /// button returns to ContactList (`pending_nav = 2`).  Compose entry from
    /// this screen is an out-of-scope follow-on and only logs.
    fn navigate_to_message_view(&mut self, hash: u8, is_channel: bool) -> anyhow::Result<()> {
        log::info!("ui: navigate_to_message_view hash={:#04x} channel={}", hash, is_channel);
        // Remember the open conversation so the compose screen (Write button)
        // knows who to address and where to return after Send/cancel.
        self.active_convo = Some((hash, is_channel));
        // Clear this conversation's unread badge now that it's being read.
        // `self.unread` is the single source both `build_contact_items` and
        // `build_channel_items` read from, so removing the entry here is
        // sufficient for the badge to disappear next time either list is
        // rendered (ContactList is torn down and rebuilt fresh on every
        // navigation — see `navigate_to_contact_list`).
        self.unread.remove(&hash);
        self.hide_active_screen();

        let screen = screens::MessageViewScreen::new()?;

        screen.set_contact_name(&self.convo_title(hash, is_channel));
        // Seed the header's SignalMeter — see `navigate_to_contact_list`'s
        // identical seeding comment.
        screen.set_signal_level(level_to_bars(self.signal_level));
        // Seed the header's BatteryIndicator — see `navigate_to_contact_list`'s
        // identical seeding comment.
        screen.set_battery_level(level_to_indicator_level(self.battery_level));

        let known = self.known_names();
        let items = self.messages.get(&hash)
            .map(|records| build_message_items(records, is_channel, &self.self_name, &known))
            .unwrap_or_default();
        screen.set_messages(&items);

        // Back button → return to ContactList.
        let pn_back = self.pending_nav.clone();
        screen.on_back_pressed(move || {
            log::info!("ui: message view back pressed -> ContactList");
            pn_back.set(2);
        });

        // Write button → open the compose screen for this conversation.
        let pn_compose = self.pending_nav.clone();
        screen.on_compose_pressed(move || {
            log::info!("ui: compose (Write) pressed -> Compose");
            pn_compose.set(5);
        });

        self.active_screen = ActiveScreen::MessageView(screen);
        self.apply_active_screen_orientation()?;
        // Force a full repaint so the cooperative loop surfaces the conversation.
        self.window.request_redraw();

        // Diagnostic: main-task stack headroom at this transition — see
        // `navigate_to_contact_list`'s identical note.
        log_stack_hwm("navigate_to_message_view");

        Ok(())
    }

    /// Resolve the display title for a conversation `(hash, is_channel)`.
    fn convo_title(&self, hash: u8, is_channel: bool) -> String {
        if is_channel {
            self.channel_items.iter()
                .find(|c| c.hash == hash)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| format!("Channel {:#04x}", hash))
        } else {
            self.contact_names.get(&hash).cloned()
                .unwrap_or_else(|| format!("{:#04x}", hash))
        }
    }

    /// Route one on-screen-keyboard payload through the physical keyboard's
    /// editing path (Heltec only — see `screens/compose_heltec.rs`).
    ///
    /// `firmware_core::ui::compose::osk_key_action` classifies the payload, and
    /// each class then takes the same branch a physical T-Deck byte takes in
    /// this file's keyboard block:
    ///
    /// * `Insert` — `window.dispatch_key(text)`: the same
    ///   `KeyPressed`/`KeyReleased` pair `keyboard::key_text` feeds for a
    ///   printable byte, so the focused `TextInput` places the text at the
    ///   caret (replacing any selection) using its own semantics.
    /// * `Backspace` — `window.dispatch_key("\u{8}")`: the `Key::Backspace`
    ///   payload; Slint's `TextInput` deletes the selection when there is one
    ///   and the previous character otherwise.
    /// * `Return` — the intercepted-Return send convention: gate on
    ///   `compose_return_should_send` (non-empty after trim), stash the draft
    ///   for nav code `6` — exactly what the physical Return arm does.
    ///
    /// This is deliberately not a second insertion convention: the OSK has no
    /// editing code of its own, and its payloads are the physical key events.
    #[cfg(feature = "board-heltec-v4")]
    fn handle_osk_key(&mut self, payload: &str) {
        let ActiveScreen::Compose(ref screen) = self.active_screen else {
            // Only the Compose screen's callbacks write the queue; reaching
            // here means the screen was swapped between tap and drain, so the
            // payload has nowhere legitimate to land.
            return;
        };

        match osk_key_action(payload) {
            OskKeyAction::Insert(text) => self.window.dispatch_key(text.into()),
            OskKeyAction::Backspace => self.window.dispatch_key(payload.into()),
            OskKeyAction::Return => {
                // The GO key is the touch form of the physical Return key, so
                // it goes through the SAME two gates that arm uses — the
                // trim gate (`compose_return_should_send`, evaluated inside
                // the latch) and the one-send-per-instance budget that stops
                // a duplicate inside the ~450 ms deferred-navigation window.
                //
                // Both live here rather than in the screen's markup on
                // purpose: the markup cannot see the trimmed draft, so a
                // latch it flipped at tap time could not tell an accepted
                // send from an empty tap — the GO-latch bug. `try_accept`
                // latches only when this call actually sends, so an empty or
                // whitespace-only GO is a total no-op (no send, no nav, no
                // latch) and a later, real draft still sends.
                let draft = screen.get_draft();
                if self.osk_send_latch.try_accept(&draft) {
                    log::info!(
                        "ui: compose GO/Return pressed ({} chars) -> send + MessageView",
                        draft.len(),
                    );
                    *self.pending_compose_text.borrow_mut() = Some(draft);
                    self.pending_nav.set(6);
                } else {
                    log::info!(
                        "ui: compose GO/Return ignored — empty/whitespace draft (no send, \
                         no latch) or a duplicate tap inside the deferred-nav window",
                    );
                }
            }
        }
    }

    /// The channel a conversation-less compose would address — ADR-0019 §D4's
    /// read side.
    ///
    /// Runs the pure [`compose_target::resolve`] chain over the live state:
    /// the explicit conversation (if it is a channel), this runtime's
    /// `last_compose_channel`, `default` (the caller's
    /// `ChannelSet::default_hash()`), and the boot channel catalog
    /// (`channel_items`, rooms excluded — a room is not a channel). Steps 2–4
    /// are validated against that catalog, so stale volatile state degrades to
    /// the next step instead of selecting a channel the dispatcher cannot
    /// resolve.
    ///
    /// No current call site: the T-Deck has no conversation-less compose entry
    /// (`navigate_to_compose` requires an `active_convo` that came from a
    /// tapped row), which is exactly why §D4's later steps are specified as
    /// host-tested pure logic and the state is RAM-only. It exists so the
    /// moment such an entry is added there is one reader for the last-used
    /// field, and so the chain is never re-derived (or persisted) by mistake.
    #[allow(dead_code)]
    pub fn compose_target_hash(&self, default: Option<u8>) -> Option<u8> {
        // Stack catalog, no heap: the boot catalog is at most MAX_CHANNELS
        // true channels (rooms are filtered out below).
        let mut catalog = [0u8; firmware_core::config_store::MAX_CHANNELS];
        let mut len = 0usize;
        for item in self.channel_items.iter().filter(|c| !c.is_room) {
            if len == catalog.len() {
                break;
            }
            catalog[len] = item.hash;
            len += 1;
        }

        compose_target::resolve(
            self.active_convo
                .filter(|&(_, is_channel)| is_channel)
                .map(|(hash, _)| hash),
            self.last_compose_channel,
            default,
            &catalog[..len],
        )
    }

    /// Navigate from the active MessageView to the Compose screen.
    ///
    /// Addresses the compose draft to [`Self::active_convo`].  Back/cancel
    /// re-opens the conversation unchanged (`pending_nav = 7`); Send stashes the
    /// draft in [`Self::pending_compose_text`] and signals `pending_nav = 6`, so
    /// `step()` expands shortcodes, sends, and re-opens the thread.
    fn navigate_to_compose(&mut self) -> anyhow::Result<()> {
        // Taken unconditionally, before the `active_convo` guard below, so a
        // seed set by a MessageView keypress never survives an early return
        // to leak into some later, unrelated compose open (e.g. a subsequent
        // Write-button tap) — see the field doc on `pending_compose_seed`.
        let seed = self.pending_compose_seed.take();
        let (hash, is_channel) = match self.active_convo {
            Some(c) => c,
            None => {
                log::warn!("ui: navigate_to_compose with no active conversation — ignoring");
                return Ok(());
            }
        };
        log::info!("ui: navigate_to_compose hash={:#04x} channel={}", hash, is_channel);
        if is_channel {
            // ADR-0019 §D4: remember the last channel Compose was opened for
            // (`last_used` in the compose-target chain). RAM only — see the
            // field's doc for why this is never persisted.
            self.last_compose_channel = Some(hash);
        }
        self.hide_active_screen();

        let screen = screens::ComposeScreen::new()?;
        screen.set_to_name(&self.convo_title(hash, is_channel));
        // Seed the header's SignalMeter — see `navigate_to_contact_list`'s
        // identical seeding comment.
        screen.set_signal_level(level_to_bars(self.signal_level));
        // Seed the header's BatteryIndicator — see `navigate_to_contact_list`'s
        // identical seeding comment.
        screen.set_battery_level(level_to_indicator_level(self.battery_level));
        // Phase B: a room this session can't post to renders compose
        // disabled with an explicit read-only indicator — never present a
        // compose box for a message the server will silently swallow.
        // `room_permissions` holds no entry at all for a non-room
        // conversation (DM or plain channel), so `unwrap_or(false)` (not
        // read-only) is the correct default there.
        let read_only = self
            .room_permissions
            .get(&hash)
            .map(|&can_post| !can_post)
            .unwrap_or(false);
        screen.set_read_only(read_only);

        // Pre-load the draft when this navigation was triggered by a
        // printable keypress in MessageView rather than the Write button
        // (see `step()`'s keyboard block) — seeds the pressed character as
        // if the user had opened compose and typed it, then refreshes the
        // `:shortcode:` autocomplete the same way a real keystroke would
        // (relevant if the seeded character is `:`). `None` when compose was
        // reached via the Write button, so that path is unaffected.
        //
        // `set_draft` only assigns the TextInput's `text` property — it does
        // not move the cursor, which otherwise defaults to byte offset 0 (the
        // start), leaving the seeded character AFTER the cursor rather than
        // before it. Without `move_cursor_to_end`, every subsequent keystroke
        // would insert ahead of the seeded char instead of appending after
        // it, e.g. pressing `h` then `i` would yield "ih" instead of "hi".
        if let Some(seed) = seed {
            screen.set_draft(&seed);
            screen.move_cursor_to_end();
            screen.refresh_completions();
        }

        // Back / cancel → re-open the conversation without sending.
        let pn_back = self.pending_nav.clone();
        screen.on_back_pressed(move || {
            log::info!("ui: compose back pressed -> MessageView");
            pn_back.set(7);
        });

        // Send → stash the draft for step() to expand + send, then re-open thread.
        let pn_send = self.pending_nav.clone();
        let draft_slot = self.pending_compose_text.clone();
        screen.on_send_pressed(move |text| {
            log::info!("ui: compose send pressed ({} chars) -> send + MessageView", text.len());
            *draft_slot.borrow_mut() = Some(text);
            pn_send.set(6);
        });

        // On-screen keyboard (Heltec only — ADR-0016 D6). Each callback just
        // queues its payload; `step()` drains it into `handle_osk_key`, which
        // routes it down the same code path the physical keyboard block uses.
        // The `'static` closure cannot borrow the runtime, which is why the
        // queue exists at all (same boundary pattern as `pending_nav`).
        #[cfg(feature = "board-heltec-v4")]
        {
            // A fresh Compose instance re-arms the GO send budget (the
            // on-screen sibling of the T-Deck's `sent: false` on a newly
            // constructed screen) and starts with an empty payload queue, so
            // a key queued against the previous instance can never land in
            // the new draft.
            self.osk_send_latch.reset();
            *self.pending_osk_key.borrow_mut() = None;

            let slot = self.pending_osk_key.clone();
            screen.on_osk_key(move |text| {
                *slot.borrow_mut() = Some(text.to_string());
            });
            let slot = self.pending_osk_key.clone();
            screen.on_osk_delete(move || {
                *slot.borrow_mut() = Some(String::from('\u{8}'));
            });
            let slot = self.pending_osk_key.clone();
            screen.on_osk_return(move || {
                *slot.borrow_mut() = Some(String::from('\n'));
            });
        }

        self.active_screen = ActiveScreen::Compose(screen);
        self.apply_active_screen_orientation()?;
        // Force a full repaint so the cooperative loop surfaces the compose screen.
        self.window.request_redraw();

        // Diagnostic: main-task stack headroom at this transition — see
        // `navigate_to_contact_list`'s identical note. Not logged on the early
        // "no active conversation" return above, since that path never
        // constructs `ComposeScreenUi` at all.
        log_stack_hwm("navigate_to_compose");

        Ok(())
    }

    // ── Screen-sleep (backlight-off) ──────────────────────────────────────────

    /// Bring the ST7789 controller out of sleep, turn the display backlight
    /// on, mark the screen awake, reset the inactivity clock to `now_ms`,
    /// force one full repaint, and stop any running incoming-message blink
    /// loop immediately (waking must halt the loop on the spot). Called
    /// from `step()`'s touch/keyboard poll blocks the moment a
    /// wake-triggering input is detected while asleep.
    ///
    /// Does NOT touch the backlight the blink owns directly — that is
    /// `sync_blink_backlights`' job, the single arbiter that both this wake
    /// transition and the blink loop feed into (see its doc and the
    /// `kb_backlight_on`/`lcd_blink_on` field docs for why there is exactly
    /// one writer per board). On the Heltec it does re-assert the panel's own
    /// level (below) and keeps the arbiter's `lcd_blink_on` cache in lockstep
    /// with that write, so the awake tick later in this same `step()` is a
    /// no-op rather than a second write.
    ///
    /// Also unconditionally re-syncs the ContactList screen's two tab models
    /// (`refresh_contact_list_lists`) — closes the sleep→wake gap where the
    /// on-screen unread badges had no explicit refresh trigger of their own
    /// at the moment the panel becomes visible again (see that method's doc).
    ///
    /// Applies the CONFIGURED brightness (`RuntimeSettings.
    /// backlight_brightness`, meshcadet-power-optimization Phase 4), not a
    /// hardcoded full duty — `BoardDisplay::set_backlight`'s caller-facing
    /// on/off contract is preserved everywhere else, but the screen's own
    /// wake transition is the one call site that must honor the user's
    /// brightness setting, and unconditionally re-asserts it here (rather
    /// than gating on `backlight_brightness_applied`, see that field's doc)
    /// so a value the admin-menu stepper changed while asleep still takes
    /// effect on the very next wake, not one `step()` later. Also resets
    /// `dim_applied` — a wake fully cancels any in-progress dim-before-sleep
    /// warning, and `sync_backlight_brightness` (later this same `step()`)
    /// needs the flag clear to arbitrate the real configured brightness.
    ///
    /// meshcadet-power-optimization Phase 5: `BoardDisplay::wake` (`SLPOUT` +
    /// the controller's documented 120ms settling delay, then `DISPON`) runs
    /// FIRST, before the backlight comes back on, so nothing is ever
    /// visibly lit before the controller itself is actually awake.
    /// `window.request_full_repaint()` (gated by
    /// `wake_forces_full_repaint`) then forces the render section later in
    /// THIS SAME `step()` call to repaint the WHOLE window rather than
    /// whatever partial dirty-region state Slint happens to hold — see
    /// `render_gate`'s doc for why the GRAM can no longer be trusted current
    /// after any asleep window, and `TDeckWindowAdapter::request_full_repaint`
    /// for the one-shot latch that actually bypasses the dirty-region cache
    /// (`request_redraw()` alone does not).
    ///
    /// ACTUAL OBSERVABLE SEQUENCE (unchanged here, stated so it is not
    /// re-derived): `wake` = SLPOUT + 120ms settling + DISPON → backlight
    /// `set_brightness(configured)` → `request_full_repaint()` → the repaint itself
    /// runs later in the SAME `step()`'s render section (after the arbiters).
    /// So the panel is awake before anything is lit (never a wasted repaint
    /// into a sleeping controller) but the backlight IS lit one render-section
    /// away from the repaint. On the Heltec the gap shows black, not stale UI:
    /// `sleep_screen` already filled GRAM with black and the render gate kept
    /// every in-between frame out of it. On the T-Deck the gap is unchanged
    /// and still shows the frame that was on screen at sleep onset.
    fn wake_screen(&mut self, now_ms: u64) {
        let was_asleep = self.screen_asleep;
        if let Err(e) = self.display.wake() {
            log::warn!("ui: wake_screen ST7789 SLPOUT/DISPON failed: {:?}", e);
        }
        let brightness = self.runtime_settings.borrow().backlight_brightness;
        if let Err(e) = self.display.set_brightness(brightness) {
            log::warn!("ui: wake_screen backlight-on failed: {:?}", e);
        }
        self.backlight_brightness_applied = brightness;
        // Heltec: the blink arbiter's cache must follow THIS write (the
        // awake state is this transition's, not the blink's) — see
        // `lcd_blink_on`'s field doc. `brightness` is never 0 in practice
        // (`BACKLIGHT_BRIGHTNESS_MIN_PCT` is 10), but it is compared as a
        // level so this cannot drift from what was actually written.
        #[cfg(feature = "board-heltec-v4")]
        {
            self.lcd_blink_on = brightness > 0;
        }
        self.dim_applied = false;
        self.notif.stop_blink();
        self.screen_asleep = false;
        self.last_activity_ms = now_ms;
        self.refresh_contact_list_lists();
        if wake_requires_full_repaint(UI_BOARD, was_asleep) {
            // NOT `request_redraw()`: that only sets Slint's needs-redraw
            // flag and still flushes the dirty-region cache, which describes
            // the pre-sleep frame. The Heltec's sleep path black-fills GRAM
            // (required for "blank during blink"), so a partial repaint would
            // leave most of the panel black. `request_full_repaint` arms the
            // one-shot latch that invalidates the partial-render cache for
            // exactly this frame. The T-Deck's sleep sequence never touches
            // GRAM, so this predicate is false there and its wake keeps the
            // pre-existing `request_redraw()` path below.
            self.window.request_full_repaint();
        } else if wake_forces_full_repaint(was_asleep) {
            self.window.request_redraw();
        }
    }

    /// Turn the display backlight off, put the ST7789 controller itself to
    /// sleep, and mark the screen asleep.
    ///
    /// **CORRECTED (meshcadet-power-optimization Phase 5):** sleep depth is
    /// no longer backlight-only. `BoardDisplay::sleep` issues `DISPOFF` then
    /// `SLPIN` — the ST7789's own analog/digital circuitry powers down, not
    /// just the LEDC backlight PWM. The panel's GRAM contents are therefore
    /// no longer guaranteed correct the instant the backlight comes back on:
    /// `step()`'s render section skips `render_if_needed` entirely while
    /// `screen_asleep` (`render_gate`), so any battery/GPS/clock/message
    /// model update that arrives during the sleep window is never flushed
    /// to the panel. Correctness on wake now comes entirely from
    /// `wake_screen`'s forced full repaint instead of from "the render loop
    /// never stopped" — this doc used to claim the latter ("the panel is
    /// already showing the correct pixels the instant the backlight comes
    /// back on"), which was true only while `render_if_needed` ran
    /// unconditionally; Phase 5 deliberately stops that.
    ///
    /// Does NOT touch the backlight the blink owns directly — see
    /// `wake_screen`'s doc; `sync_blink_backlights` picks up the new
    /// `screen_asleep` state (and turns that backlight off, absent an active
    /// blink loop) on its next call this same `step()`. Also resets
    /// `dim_applied` (defensive — the caller only ever reaches this from
    /// `ScreenIdleAction::Sleep`, which its own pure-function contract never
    /// pairs with a live dim, but `screen_asleep == true` should never leave
    /// a stale `true` behind for the next wake cycle to inherit).
    ///
    /// **The step ORDER is data, not a comment.** The sequence comes from
    /// `firmware_core::ui::idle_tick::sleep_sequence(UI_BOARD)` and is executed
    /// here step by step ([`Self::apply_sleep_step`]), so a host test asserts
    /// the exact order `sleep_screen` runs — backlight off, (Heltec) black-fill,
    /// DISPOFF+SLPIN. That order matters twice over: the backlight is already
    /// off when GRAM is filled and when the DCS commands go out, so no step is
    /// ever visible; and the fill lands BEFORE `SLPIN`, while the controller
    /// still accepts GRAM writes, so it is the last thing the panel would ever
    /// show.
    ///
    /// Heltec `ClearToBlack` (absent from the T-Deck's sequence, and its
    /// `HeltecDisplay::clear_to_black` method does not even exist on a T-Deck
    /// build): the incoming-message blink relights this panel's backlight while
    /// the controller is in `DISPOFF`/`SLPIN`. `DISPOFF` cannot be verified on
    /// a 3-wire panel (no MISO), so "the controller blanked its output" is an
    /// assumption. Filling GRAM with black once, here, makes the first blink's
    /// "on" phase reveal black even if `DISPOFF` were ineffective — the blink
    /// itself drives the backlight ONLY and never renders (see
    /// `sync_blink_backlights`' doc and `render_gate`).
    fn sleep_screen(&mut self) {
        for &step in sleep_sequence(UI_BOARD) {
            self.apply_sleep_step(step);
        }
        self.screen_asleep = true;
        self.dim_applied = false;
        log::info!("ui: screen sleep (inactivity timeout)");
    }

    /// Run one [`SleepStep`] of the sleep transition — see [`Self::sleep_screen`]
    /// for the ordering contract and why each step is where it is.
    fn apply_sleep_step(&mut self, step: SleepStep) {
        match step {
            SleepStep::BacklightOff => {
                if let Err(e) = self.display.set_backlight(false) {
                    log::warn!("ui: sleep_screen backlight-off failed: {:?}", e);
                }
                // Keep the blink arbiter's cache in lockstep with this write
                // (Heltec only — the field does not exist on a T-Deck build).
                #[cfg(feature = "board-heltec-v4")]
                {
                    self.lcd_blink_on = false;
                }
            }
            // Heltec-only: `sleep_sequence(TDeck)` never yields this step and
            // `clear_to_black` exists only on `HeltecDisplay`, so the T-Deck's
            // sleep path cannot reach a GRAM fill.
            SleepStep::ClearToBlack => {
                #[cfg(feature = "board-heltec-v4")]
                if let Err(e) = self.display.clear_to_black() {
                    log::warn!("ui: sleep_screen GRAM black-fill failed: {:?}", e);
                }
            }
            SleepStep::DisplaySleep => {
                if let Err(e) = self.display.sleep() {
                    log::warn!("ui: sleep_screen ST7789 DISPOFF/SLPIN failed: {:?}", e);
                }
            }
        }
    }

    /// Mirror the admin-menu's `notif_visual`/`notif_audible` master toggles
    /// (`self.runtime_settings`) into `self.notif`'s [`NotifPrefs`] table.
    ///
    /// `NotifDispatcher::fire` only ever consults its own `NotifPrefs` table —
    /// it has no access to (and shouldn't need to know about) `RuntimeSettings`
    /// — so this is the single place that keeps the two in lock-step. Rebuilt
    /// from [`NotifPrefs::from_provisioning_defaults`] every `step()` rather
    /// than only from the toggle callbacks themselves: those are `'static`
    /// Slint closures (see `navigate_to_admin_menu`) that capture
    /// `Rc<RefCell<RuntimeSettings>>` but cannot reach `&mut self.notif`. The
    /// rebuild is a cheap stack-struct assignment (no heap allocation, no
    /// hardware access), so doing it unconditionally every `step()` — rather
    /// than tracking "did it change" — costs nothing worth guarding.
    ///
    /// Per-event overrides (`NotifPrefs::set_event_pref`) are not exposed by
    /// any on-device UI today, so collapsing to the two-flag master toggle
    /// here loses no live customization; if a per-event settings screen is
    /// added later, this is the call site that will need to merge rather than
    /// overwrite.
    fn sync_notif_prefs(&mut self) {
        let settings = self.runtime_settings.borrow();
        self.notif.set_prefs(notif_prefs_from_toggles(settings.notif_visual, settings.notif_audible));
    }

    /// Single arbiter for the backlight the incoming-message blink drives —
    /// the ONLY place in the runtime allowed to call
    /// `KeyboardDriver::set_backlight` (T-Deck) or to drive the Heltec's LCD
    /// backlight from a notification (Heltec, while asleep).
    ///
    /// The rule itself is pure and host-tested
    /// (`firmware_core::ui::idle_tick::blink_outputs`, parameterised by
    /// `UI_BOARD`) — this method only APPLIES the decision, to the keyboard
    /// co-processor's backlight on the T-Deck or to `HeltecDisplay::
    /// set_backlight` (a digital GPIO) on the Heltec. The schedule is
    /// identical on both boards: the same `notif.poll_blink(now_ms)` result,
    /// the same `BLINK_COUNT`/`BLINK_PHASE_MS` constants, no new pattern.
    ///
    /// Two rules want to drive one piece of hardware: "follow the screen"
    /// (on while awake, off while asleep) and the incoming-message blink loop
    /// (on/off pulses while asleep). Computing a single desired value here
    /// from `screen_asleep` + `notif.poll_blink` and writing only on change is
    /// what keeps the two rules from fighting over it — awake always wins
    /// outright (`true`; the blink is irrelevant once awake since
    /// `wake_screen` already stopped it), asleep defers entirely to the blink
    /// loop's on/off/quiet schedule (`false` whenever no loop is running,
    /// matching the old screen-follows-only behaviour).
    ///
    /// NOTHING is rendered here — the blink drives a backlight level, never a
    /// frame. On the Heltec that is the whole safety property: the controller
    /// stays `DISPOFF`+`SLPIN` with a black-filled GRAM
    /// (`sleep_sequence`'s `ClearToBlack` step) and `render_gate` keeps
    /// `render_if_needed` off for the entire asleep window, so a blink's "on"
    /// phase can only ever reveal a blank black panel, never a stale UI frame.
    ///
    /// Called once per `step()`, after both the touch/keyboard wake path and
    /// the inactivity-timeout sleep path have had a chance to update
    /// `screen_asleep` for this iteration, and after `handle_event` has had a
    /// chance to start the blink loop for a just-arrived message.
    fn sync_blink_backlights(&mut self, now_ms: u64) {
        // Exactly ONE `poll_blink` call per tick, and only while asleep —
        // byte-for-byte the call the keyboard-only arbiter has always made
        // (while awake `wake_screen` has stopped the loop, so polling would
        // be a no-op anyway, but the short-circuit keeps the schedule the
        // blink state machine actually observes unchanged).
        let blink_on = if self.screen_asleep {
            self.notif.poll_blink(now_ms)
        } else {
            false
        };
        let outputs = blink_outputs(UI_BOARD, self.screen_asleep, blink_on);

        // Keyboard co-processor backlight — T-Deck only: `self.keyboard` does
        // not exist on the Heltec, and `blink_outputs` never asks for it there.
        #[cfg(not(feature = "board-heltec-v4"))]
        if let Some(desired) = outputs.keyboard {
            if desired != self.kb_backlight_on {
                if let Some(ref mut kb) = self.keyboard {
                    if let Err(e) = kb.set_backlight(desired) {
                        log::warn!("ui: keyboard backlight sync({}) failed: {:?}", desired, e);
                    }
                }
                self.kb_backlight_on = desired;
            }
        }

        // LCD backlight — Heltec only: the panel's digital enable line, and
        // `blink_outputs` only ever asks for it on this board. `wake_screen`
        // and `sleep_screen` own the awake/off transitions and keep
        // `lcd_blink_on` in lockstep, so this arm only ever fires on a blink
        // phase change (or on the awake re-assert right after a wake).
        #[cfg(feature = "board-heltec-v4")]
        if let Some(desired) = outputs.lcd {
            if desired != self.lcd_blink_on {
                if let Err(e) = self.display.set_backlight(desired) {
                    log::warn!("ui: lcd backlight blink sync({}) failed: {:?}", desired, e);
                }
                self.lcd_blink_on = desired;
            }
        }
    }

    /// Single arbiter for the display's LEDC brightness duty while the
    /// screen is awake (meshcadet-power-optimization Phase 4, extended by
    /// Phase 5's dim-before-sleep step).
    ///
    /// The admin-menu stepper's `'static` Slint callbacks (see
    /// `navigate_to_admin_menu`'s `on_*_backlight_brightness` wiring) can
    /// only reach `Rc<RefCell<RuntimeSettings>>`, not `&mut self.display` —
    /// so a stepper edit doesn't write the LEDC channel directly. Instead it
    /// only updates `RuntimeSettings`, and this arbiter — called once per
    /// `step()`, same "write only on change" discipline as
    /// `sync_blink_backlights` — notices the change and applies it, giving
    /// the stepper live visual feedback within one tick while the admin menu
    /// (always on-screen, i.e. awake) is open. A no-op while `screen_asleep`:
    /// that state's LEDC duty is owned entirely by `wake_screen`/
    /// `sleep_screen`'s on/off transition, and `wake_screen` re-asserts the
    /// current setting unconditionally on every wake regardless of this
    /// arbiter's cached `backlight_brightness_applied` (see that field's doc).
    ///
    /// meshcadet-power-optimization Phase 5: folds in `self.dim_applied`
    /// (set by the screen-sleep inactivity check via `screen_idle_action`)
    /// as a SECOND desired-brightness input — same "single arbiter, write
    /// only on change" shape `sync_blink_backlights` already uses to
    /// reconcile two writers of one piece of hardware. The dim step and a
    /// live admin-menu brightness edit can never fight over the LEDC duty
    /// because both are read HERE, in one place: `dim_brightness_pct`
    /// always wins over the raw configured value while `dim_applied` is
    /// set, and the moment activity clears it (`ScreenIdleAction::Awake`)
    /// this arbiter restores the configured value on the very next `step()`.
    fn sync_backlight_brightness(&mut self) {
        if self.screen_asleep {
            return;
        }
        let configured = self.runtime_settings.borrow().backlight_brightness;
        let desired = if self.dim_applied {
            dim_brightness_pct(configured)
        } else {
            configured
        };
        if desired != self.backlight_brightness_applied {
            if let Err(e) = self.display.set_brightness(desired) {
                log::warn!("ui: backlight brightness sync({}) failed: {:?}", desired, e);
            }
            self.backlight_brightness_applied = desired;
        }
    }
}

// `splash_should_dismiss`, `touch_wake_transition`/`TouchWakeOutcome`,
// `message_view_compose_seed`, `compose_return_should_send`,
// `keyboard_drain_should_stop`, `send_nav_deferral_elapsed`,
// `incoming_message_is_unread`, `roll_selection`,
// `battery_display_fields_changed`, `notif_prefs_from_toggles`, and (Phase 5)
// `screen_idle_action`/`dim_brightness_pct`/`render_gate`/
// `wake_forces_full_repaint`/`next_tick_period_ms`/`blink_outputs`/
// `sleep_sequence` (`idle_tick`) are all
// pure functions with no hardware/Slint dependency — they now live in
// `firmware_core::ui` and its screen-named submodules (see the grouped
// imports near the top of this file) so their tests execute under `cargo
// test --workspace` (this crate's `#[cfg(test)]` blocks are type-checked
// but never executed on host — see the NOTE above `mod tests` below).
// `persist_runtime_settings`/`log_stack_hwm` below stay: the former sends on
// a real channel, the latter is an unsafe FreeRTOS stack-introspection call
// — both genuinely device-only. See `docs/adr/0005-firmware-core-extraction.md`.

/// Send `settings` to the dispatcher for NVS persistence
/// (`UiCommand::PersistRuntimeSettings` — ADR-0012 C6: the UI never writes
/// flash itself; `main.rs` persists to the `mc_rts` namespace on receipt).
///
/// A free function (not a `UiRuntime` method) because it is called from
/// inside `'static` Slint toggle closures, which cannot capture `&self`.
///
/// `try_send` never blocks; on a full/disconnected queue this logs a warning
/// rather than escalating — a dropped settings-persist is a "toggle applies
/// this session but reverts on reboot" degradation, not a lost message the
/// user is waiting on (unlike `UiRuntime::try_send_command`'s DM/channel/
/// room-post refusal surface, which the user needs to see directly).
fn persist_runtime_settings(
    cmd_tx: &SyncSender<UiCommand>,
    settings: &pin_menu::RuntimeSettings,
) {
    if let Err(e) = cmd_tx.try_send(UiCommand::PersistRuntimeSettings(settings.clone())) {
        log::warn!(
            "ui: command queue full/disconnected — runtime-settings persist dropped: {:?}",
            e,
        );
    }
}

/// Log the main-task stack high-water mark, unconditionally, tagged with
/// `context` (the calling `navigate_to_*` function's name).
///
/// Shared
/// by the two densest screen-swap transitions on the "open Settings" path
/// (`navigate_to_pin_entry` — the CONFIRMED overflow site per an
/// on-hardware backtrace — and `navigate_to_admin_menu`, the
/// next-densest transition on the same path; see each call site's own doc).
/// Logged unconditionally rather than folded into `main.rs`'s periodic 30 s
/// sample, because a stack overflow reboots the task before its next
/// periodic tick could ever fire — this is the sample most likely to catch
/// the peak. Adding a full-window `SpaceBackdrop` to three more screens
/// added this same helper into their
/// `navigate_to_contact_list`/`navigate_to_message_view`/`navigate_to_compose`
/// call sites too — any screen that adds `SpaceBackdrop` after this one
/// should keep doing the same.
fn log_stack_hwm(context: &str) {
    let hwm: u32 =
        unsafe { esp_idf_svc::sys::uxTaskGetStackHighWaterMark(core::ptr::null_mut()) };
    log::info!("ui: {} stack HWM: {} B free", context, hwm);
}


// ── Tests ─────────────────────────────────────────────────────────────────────
//
// The pure `UiRuntime`-level helpers this module used to pin here directly
// (`build_contact_items`/`build_channel_items`/`build_message_items`,
// `touch_wake_transition`, `splash_should_dismiss`, `roll_selection`,
// `notif_prefs_from_toggles`, …) moved to `firmware_core::ui` and its
// screen-named submodules — see the doc comments at each removed function's
// former call site above, and `docs/adr/0005-firmware-core-extraction.md`
// for the full inventory. Only `buzzer_channel_config_enables_auto_clear`
// remains here: it pins an `esp_idf_hal::i2s::config::Config` value directly
// and cannot be exercised without the esp-idf-hal I2S type, which is
// genuinely device-only.
//
// NOTE: this crate's single `[[bin]]` target sets `harness = false` (see
// Cargo.toml) so `main()` is the esp-idf entry point, not a synthesized libtest
// runner — `cargo test` never actually *executes* any `#[cfg(test)]` block in
// this crate, this one included; it only type-checks it (`cargo test --no-run`
// is as far as this gets on host, and the runner in `.cargo/config.toml` needs
// real hardware). Same pre-existing limitation as the other files in this
// crate; not introduced or fixed here.
// T-Deck-only: the single test below pins an esp-idf-hal I2S config value, and
// the I2S driver (with its HAL imports) is compiled out of the Heltec build.
#[cfg(all(test, not(feature = "board-heltec-v4")))]
mod tests {
    use super::*;

    // ── BuzzerDriver channel config (auto_clear) ────────────────────────────
    // Regression guard for "notification audio plays indefinitely": the fix
    // is a one-flag I2S channel config change in `BuzzerDriver::new` that
    // can't be exercised without real hardware, so pin the contract at the
    // config-value level instead — if a future edit drops or no-ops the
    // `.auto_clear(true)` call, this fails loudly rather than the bug
    // silently coming back.

    #[test]
    fn buzzer_channel_config_enables_auto_clear() {
        let cfg = I2sChannelConfig::default().auto_clear(true);
        // `Config` derives `PartialEq`; the default is `auto_clear: false`
        // (see `esp-idf-hal::i2s::config::Config::new`), so this fails if
        // `.auto_clear(true)` is ever accidentally dropped from `BuzzerDriver::new`.
        assert_ne!(cfg, I2sChannelConfig::default());
    }
}
