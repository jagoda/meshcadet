// SPDX-License-Identifier: GPL-3.0-only
//! CHSC6x capacitive touch controller — pure wire decode, byte-width
//! selection, tap debounce and landscape coordinate transform for the Heltec
//! V4 expansion kit's touch panel.
//!
//! This module is deliberately the **pure, host-testable half** of that
//! driver: no I2C transport, no GPIO/INT ownership, no `esp-idf`, no Slint.
//! The hardware half (register write, 5-byte burst read, INT pin setup) stays
//! out of this crate entirely — exactly the `firmware-core` split described
//! in `docs/adr/0005-firmware-core-extraction.md`. Everything here is a
//! function of bytes and a millisecond clock, so the whole bring-up risk
//! below can be argued about under `cargo test` before any panel exists.
//!
//! # The protocol, as every existing driver agrees on it
//!
//! - 7-bit I2C address [`CHSC6X_I2C_ADDR`] (`0x2E`).
//! - One read per poll: a 5-byte burst starting at register
//!   [`CHSC6X_REG_STATUS`] (`0x00`).
//! - Byte layout: `[0]` = pressed / touch count (`0x01` down, `0x00` up),
//!   `[2]` = X, `[4]` = Y. Bytes `[1]` and `[3]` are unused by the 8-bit
//!   layout.
//! - There is **no status/clear register** (unlike the GT911's `0x814E`):
//!   state is simply re-read, so there is no buffer-ready handshake and no
//!   "you must clear me" step.
//! - The `INT` line is **active-low** and is the more reliable press signal
//!   than `[0]`: LovyanGFX explicitly notes that `[0]` can read `0x00` even
//!   while a finger is down. See [`decode_sample`]'s policy section for how
//!   this module reconciles the two signals.
//!
//! Cross-checked against LovyanGFX, Seeed's `esp_lcd_touch_chsc6x`, ESPHome,
//! espp and Zephyr — all agree on the address, the 5-byte read, the offsets
//! and the active-low INT.
//!
//! # The byte-width ambiguity (read this before trusting X/Y)
//!
//! Every one of those drivers reads X and Y as **single bytes**, i.e. a raw
//! range of `0..=255`. This panel's Y axis is **320 px**. Both of these
//! cannot be true at full resolution:
//!
//! 1. *(most likely)* the controller reports a **scaled** `0..=255` space per
//!    axis, so Y=255 means 319 on the glass and an 8-bit driver must expand
//!    `0..255` → `0..319` (a `× 1.25` stretch, with a visible `~1.25 px`
//!    quantization step), or
//! 2. the burst is really **12-bit little-endian pairs** — X at `[2..4]`,
//!    Y at `[4..6]` — and every existing driver only ever sees the low half
//!    because it stops the read at 5 bytes, or
//! 3. the 8-bit read is simply **lossy/truncated**: raw `[4]` saturates at
//!    `255` over roughly the bottom 64 px of the panel, making the bottom
//!    fifth of the screen effectively untouchable.
//!
//! Which one it is cannot be decided from the protocol docs — it has to be
//! measured. So the byte width is a **first-class, one-line-switchable**
//! config: [`Chsc6xEncoding`], defaulting to [`Chsc6xEncoding::Bits8`]
//! (what every shipped driver does) and supporting
//! [`Chsc6xEncoding::Bits12Le`] (a 6-byte read, X at `[2..4]`, Y at
//! `[4..6]`, masked to 12 bits) with no other code change.
//!
//! ## What a bring-up run must print to resolve it
//!
//! **Read 6 bytes, not 5, for the duration of the diagnostic.** The whole
//! question is whether `[3]`/`[5]` carry anything, and `decode_sample`
//! deliberately rejects a 6-byte buffer under [`Chsc6xEncoding::Bits8`] —
//! so log the burst decoded as [`Chsc6xEncoding::Bits12Le`], whose
//! `raw_xy` is then the pair interpretation (`[2] + 256*[3]`,
//! `[4] + 256*[5]`) and whose `raw=[..]` line shows all six bytes. Once the
//! width is settled, switch to that encoding at its own exact length.
//!
//! **Decode that 6-byte diagnostic read as `Bits12Le`, never `Bits8`** — a
//! 6-byte buffer under `Bits8` is a [`Chsc6xDecodeError::LongBuffer`], by
//! design (pinned by
//! `six_byte_diagnostic_read_must_be_decoded_as_bits12_not_bits8`, and see
//! [`decode_sample`]'s own doc for why the extra bytes are rejected rather
//! than tolerated: silently ignoring them would equally accept a
//! wrong-register or off-by-one-length read and hand back
//! plausible-looking coordinates, which is exactly the failure this driver
//! must not have). A rejected diagnostic read costs one line of code; a
//! misaligned axis costs a hardware bring-up session.
//!
//! Log one [`Chsc6xReport`] per poll at 5–10 Hz while dragging a finger:
//! straight down the panel's **left edge**, then across its **top edge**.
//! [`Chsc6xReport`]'s `Display` already prints the INT level, the press byte,
//! the selected encoding, the decoded sample and the raw bytes, e.g.
//!
//! ```text
//! chsc6x int=asserted press=0x01 enc=bits12le sample=touched(120,200) raw=[01 00 78 00 C8 00]
//! ```
//!
//! Then read off the answers:
//!
//! - **Are `raw[3]` and `raw[5]` ever non-zero?** If they stay `0x00` at
//!   every position on the glass, the layout is 8-bit (hypothesis 1 or 3).
//!   If `raw[5]` steps up (e.g. `0x01`) partway down the panel while
//!   `raw[4]` wraps, the layout is 12-bit pairs — switch the config to
//!   [`Chsc6xEncoding::Bits12Le`] and re-run; Y should then sweep a clean
//!   `0..=319`. (A non-zero `raw[3]` while dragging along the **left** edge
//!   would say the same for X, though X at 240 px fits 8 bits.)
//! - **Does `raw[4]` reach 255 (or `0x0FFF`) before the finger reaches the
//!   physical bottom edge, and then stay pinned?** That is hypothesis 3
//!   (lossy truncation): the 8-bit read cannot address the whole axis.
//! - **If `raw[4]` does sweep its full range across the whole height**, the
//!   panel is 8-bit-scaled (hypothesis 1). Note both the raw value at the
//!   top edge and at the bottom edge, and pass a `native` extent to
//!   [`Chsc6xTransform`] that matches what the controller actually reports
//!   (e.g. `(240, 256)` for a `240 × 0..255` space) — the transform is
//!   parameterised precisely so this is a config value, not a code edit.
//! - **Sanity check either way:** the diagonal from `raw` `(0,0)` to
//!   `(raw_x_max, raw_y_max)` must be the one that lands at screen
//!   `(319,239)`..`(0,0)` ([`Chsc6xOrientation::SwappedMirrored`]). If the
//!   axes are not mirrored, or not swapped, the touch lands in a rotated /
//!   flipped quadrant — see [`Chsc6xOrientation`].
//!
//! # What is deliberately NOT here
//!
//! No I2C traits (`embedded-hal` or otherwise), no register writes, no INT
//! GPIO/ISR plumbing, no UI wiring. `firmware/src/ui/touch.rs` (the GT911
//! driver) and the `UiRuntime` dispatch path are untouched by this module.

use std::fmt;

// `TouchKind` (the gesture kind the UI already dispatches) and
// `silence_implies_release` (the existing release-by-silence predicate) are
// reused rather than duplicated: the CHSC6x debouncer below answers exactly
// the same questions the GT911 path answers. `GT911_MIN_RELIABLE_TAP_MS` is
// aliased, not re-declared — see `CHSC6X_MAX_POLL_GAP_MS`.
use crate::ui::touch::{silence_implies_release, TouchKind, GT911_MIN_RELIABLE_TAP_MS};

// ─── wire-level constants ───────────────────────────────────────────────────

/// 7-bit I2C address of the CHSC6x.
pub const CHSC6X_I2C_ADDR: u8 = 0x2E;

/// Register the status/touch burst starts at (`0x00`).
///
/// There is no separate status or clear register on this controller: the
/// whole state is the burst read itself.
pub const CHSC6X_REG_STATUS: u8 = 0x00;

/// Length of one poll's read for the 8-bit layout (bytes `[0..5]`).
pub const CHSC6X_READ_LEN: usize = 5;

/// Length of one poll's read for the 12-bit little-endian-pair layout
/// (bytes `[0..6]`: X needs `[2..4]`, Y needs `[4..6]`).
pub const CHSC6X_READ_LEN_12BIT: usize = 6;

/// Largest read any supported [`Chsc6xEncoding`] needs — the size of
/// [`Chsc6xReport::raw`], so a report never allocates.
pub const CHSC6X_MAX_READ_LEN: usize = CHSC6X_READ_LEN_12BIT;

/// Byte index of the pressed / touch-count byte within the burst.
pub const CHSC6X_IDX_PRESS: usize = 0;

/// Byte index of X within the burst (both encodings).
pub const CHSC6X_IDX_X: usize = 2;

/// Byte index of Y within the burst (both encodings).
pub const CHSC6X_IDX_Y: usize = 4;

/// The controller's **native** (portrait) extent, i.e. raw X spans
/// `0..=239` and raw Y spans `0..=319`, for the panel on the Heltec V4
/// expansion kit.
///
/// This is the extent *after* the byte-width question in the module doc is
/// resolved: under an 8-bit report the raw numbers may only span
/// `0..=255` and need a `native` that says so (e.g. `(240, 256)`) — which is
/// why every transform below takes the extent as a parameter instead of
/// hard-coding this one.
pub const CHSC6X_NATIVE_EXTENT: (u16, u16) = (240, 320);

/// The landscape UI's extent, i.e. what the swap-and-mirror transform targets.
pub const UI_SCREEN_EXTENT: (u16, u16) = (320, 240);

// ─── byte width ────────────────────────────────────────────────────────────

/// How the controller encodes X and Y in the status burst.
///
/// See the module doc's "byte-width ambiguity" section: this exists because
/// every published driver reads single bytes while this panel's Y axis is
/// 320 px, so the true encoding has to be settled on hardware, and settling
/// it must not mean rewriting the driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chsc6xEncoding {
    /// Bytes `[2]` and `[4]` are X and Y directly — the layout every
    /// existing driver uses, and therefore the default.
    #[default]
    Bits8,
    /// `[2..4]` is X and `[4..6]` is Y, each a **little-endian 16-bit
    /// value masked to its low 12 bits** (any upper nibble belongs to other
    /// fields and is discarded). Requires a 6-byte read
    /// ([`CHSC6X_READ_LEN_12BIT`]).
    Bits12Le,
}

impl Chsc6xEncoding {
    /// Exact number of bytes one poll must supply for this encoding.
    pub const fn read_len(self) -> usize {
        match self {
            Chsc6xEncoding::Bits8 => CHSC6X_READ_LEN,
            Chsc6xEncoding::Bits12Le => CHSC6X_READ_LEN_12BIT,
        }
    }

    /// Largest raw value this encoding can express (its widest addressable
    /// coordinate), used by the fuzz test's range assertion.
    pub const fn max_raw(self) -> u16 {
        match self {
            Chsc6xEncoding::Bits8 => u8::MAX as u16,
            Chsc6xEncoding::Bits12Le => 0x0FFF,
        }
    }

    /// Short stable tag for bring-up log lines (`Display` for
    /// [`Chsc6xReport`]).
    pub const fn as_str(self) -> &'static str {
        match self {
            Chsc6xEncoding::Bits8 => "bits8",
            Chsc6xEncoding::Bits12Le => "bits12le",
        }
    }
}

// ─── decode ────────────────────────────────────────────────────────────────

/// What one status burst says about contact, in raw controller coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chsc6xSample {
    /// A contact is asserted. `x`/`y` are **raw** controller values in the
    /// selected [`Chsc6xEncoding`]'s space — pass them through
    /// [`Chsc6xTransform`] to get UI pixels.
    Touched { x: u16, y: u16 },
    /// No contact. Coordinates, if any, are meaningless (the controller
    /// re-reads its last frame).
    Released,
}

impl fmt::Display for Chsc6xSample {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Chsc6xSample::Touched { x, y } => write!(f, "touched({},{})", x, y),
            Chsc6xSample::Released => f.write_str("released"),
        }
    }
}

/// Everything one decoded poll saw — the decision plus the evidence behind
/// it, because the whole point of this module is a hardware bring-up in
/// which the evidence is what settles the module doc's open questions.
///
/// Log this (it implements [`fmt::Display`]) rather than just the
/// [`Chsc6xSample`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xReport {
    /// The decoded outcome.
    pub sample: Chsc6xSample,
    /// `raw[0]` verbatim — the controller's own pressed/touch-count byte,
    /// kept even when [`Chsc6xReport::int_asserted`] overrode it.
    pub press_byte: u8,
    /// `true` = the INT line was **LOW**, i.e. asserted (the line is
    /// active-low). Recorded verbatim for the same reason as `press_byte`.
    pub int_asserted: bool,
    /// The encoding this burst was decoded with.
    pub encoding: Chsc6xEncoding,
    /// Raw X/Y as decoded (before the transform), reported even when
    /// `sample` is [`Chsc6xSample::Released`] — a released frame's leftovers
    /// are exactly what tells bring-up how wide the controller's coordinate
    /// space really is at each edge of the glass.
    pub raw_xy: (u16, u16),
    /// The bytes exactly as read, zero-padded past [`Chsc6xReport::raw_len`].
    pub raw: [u8; CHSC6X_MAX_READ_LEN],
    /// How many of [`Chsc6xReport::raw`] are real (`encoding.read_len()`).
    pub raw_len: usize,
}

impl Chsc6xReport {
    /// The real bytes of the burst (no zero padding).
    pub fn raw_slice(&self) -> &[u8] {
        &self.raw[..self.raw_len]
    }

    /// `true` when the press byte and the INT line disagree about contact —
    /// the case the module doc's policy section is about. Worth logging
    /// verbatim during bring-up: repeated `true` here means the panel really
    /// does report `press == 0` while pressed (LovyanGFX's caveat), which is
    /// the signal to revisit [`contact_asserted`].
    pub fn signals_disagree(&self) -> bool {
        (self.press_byte != 0) != self.int_asserted
    }
}

impl fmt::Display for Chsc6xReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "chsc6x int={} press=0x{:02X} enc={} sample={} raw=[",
            if self.int_asserted {
                "asserted"
            } else {
                "released"
            },
            self.press_byte,
            self.encoding.as_str(),
            self.sample,
        )?;
        for (i, byte) in self.raw_slice().iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{:02X}", byte)?;
        }
        f.write_str("]")
    }
}

/// Typed decode failure — a mis-sized read is reported, never indexed past
/// and never panicked on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chsc6xDecodeError {
    /// Fewer bytes than the selected encoding needs (a truncated I2C read).
    ShortBuffer {
        /// Bytes actually supplied.
        got: usize,
        /// Bytes the encoding needs (`encoding.read_len()`).
        expected: usize,
    },
    /// More bytes than the selected encoding's fixed read — a mis-sized
    /// transaction. Rejected rather than ignored: silently decoding the first
    /// N bytes of a longer buffer is exactly how a wrong-register read turns
    /// into plausible-looking coordinates.
    LongBuffer {
        /// Bytes actually supplied.
        got: usize,
        /// Bytes the encoding expects (`encoding.read_len()`).
        expected: usize,
    },
}

impl fmt::Display for Chsc6xDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Chsc6xDecodeError::ShortBuffer { got, expected } => {
                write!(
                    f,
                    "chsc6x read truncated: got {} byte(s), layout needs {}",
                    got, expected
                )
            }
            Chsc6xDecodeError::LongBuffer { got, expected } => {
                write!(
                    f,
                    "chsc6x read over-long: got {} byte(s), layout expects exactly {}",
                    got, expected
                )
            }
        }
    }
}

impl std::error::Error for Chsc6xDecodeError {}

/// The contact policy: press byte **and** INT line must both say "down".
///
/// - `press_byte == 0` is [`Chsc6xSample::Released`] (the documented
///   protocol meaning of byte `[0]`).
/// - A **deasserted (high) INT line vetoes** a `0x01` press byte. This is
///   the "INT high while the press byte says down" resolution: the INT line
///   is the more reliable press signal (LovyanGFX), a deasserted line means
///   no finger is on the glass, and the conservative choice is the one that
///   cannot fabricate a phantom touch — a stale `0x01` therefore reads as
///   [`Chsc6xSample::Released`], with `press_byte` preserved in the
///   [`Chsc6xReport`] so the disagreement stays visible.
///
/// The *other* direction is deliberately NOT symmetric: with INT asserted
/// but `press_byte == 0` this returns `false` (released) even though
/// LovyanGFX's caveat says that combination can be a real press. Reporting
/// a touch with no contact byte would fabricate contacts out of bus noise;
/// reporting a release for a real press loses a tap instead. Losing is the
/// recoverable failure, and the report's `signals_disagree()` + raw bytes
/// make the situation obvious in the bring-up log. If hardware shows
/// `press_byte == 0` during real contacts, flip this ONE function to
/// `int_asserted || press_byte != 0` — every caller and test goes through
/// it.
pub fn contact_asserted(press_byte: u8, int_asserted: bool) -> bool {
    int_asserted && press_byte != 0
}

/// Decode one status burst into a [`Chsc6xReport`].
///
/// Pure: no I2C, no clock, no GPIO — the caller reads the bytes and samples
/// the INT level, this decides what they mean. `int_asserted` is `true` when
/// the **active-low** INT line reads LOW.
///
/// Returns [`Chsc6xDecodeError`] for any buffer whose length is not exactly
/// `encoding.read_len()` (see that enum for why an over-long buffer is an
/// error rather than a tolerated extra). Never panics on any input,
/// including empty and garbage buffers.
///
/// Concretely for the module doc's byte-width diagnostic: the 6-byte read it
/// asks for is a valid [`Chsc6xEncoding::Bits12Le`] input and a
/// [`Chsc6xDecodeError::LongBuffer`] under [`Chsc6xEncoding::Bits8`]. Decode
/// it as `Bits12Le`.
pub fn decode_sample(
    buf: &[u8],
    encoding: Chsc6xEncoding,
    int_asserted: bool,
) -> Result<Chsc6xReport, Chsc6xDecodeError> {
    let expected = encoding.read_len();
    if buf.len() < expected {
        return Err(Chsc6xDecodeError::ShortBuffer {
            got: buf.len(),
            expected,
        });
    }
    if buf.len() > expected {
        return Err(Chsc6xDecodeError::LongBuffer {
            got: buf.len(),
            expected,
        });
    }

    let press_byte = buf[CHSC6X_IDX_PRESS];
    let raw_xy = match encoding {
        // The 8-bit layout reads `[2]` and `[4]` as the values themselves;
        // `[1]`/`[3]` are unused (and are NOT high bytes here — see the
        // 12-bit arm).
        Chsc6xEncoding::Bits8 => (buf[CHSC6X_IDX_X] as u16, buf[CHSC6X_IDX_Y] as u16),
        // 12-bit: little-endian pairs at `[2..4]` / `[4..6]`, masked to the
        // documented 12 significant bits.
        Chsc6xEncoding::Bits12Le => (
            u16::from_le_bytes([buf[CHSC6X_IDX_X], buf[CHSC6X_IDX_X + 1]]) & 0x0FFF,
            u16::from_le_bytes([buf[CHSC6X_IDX_Y], buf[CHSC6X_IDX_Y + 1]]) & 0x0FFF,
        ),
    };

    let mut raw = [0u8; CHSC6X_MAX_READ_LEN];
    raw[..expected].copy_from_slice(buf);

    let sample = if contact_asserted(press_byte, int_asserted) {
        Chsc6xSample::Touched {
            x: raw_xy.0,
            y: raw_xy.1,
        }
    } else {
        Chsc6xSample::Released
    };

    Ok(Chsc6xReport {
        sample,
        press_byte,
        int_asserted,
        encoding,
        raw_xy,
        raw,
        raw_len: expected,
    })
}

// ─── debounce / settle ─────────────────────────────────────────────────────

/// Shortest continuous contact, in milliseconds, before a press is reported
/// to the UI.
///
/// **Why this is CHSC6x-specific and not `GT911_MIN_RELIABLE_TAP_MS`:** the
/// GT911 path has no press-stability filter at all — `TouchDriver::poll_event`
/// emits `Pressed` from the first buffer-ready frame with a non-zero count,
/// because the GT911 only publishes complete frames behind that handshake.
/// The CHSC6x has no ready/clear register, so every poll is a live read of a
/// bare INT level; a contact landing or rolling off near a panel edge can
/// chatter for a few frames and a single frame taken exactly at contact can
/// carry a garbage coordinate. Two report periods (the CHSC6x reports on the
/// order of 10 ms, the same ~100 Hz class as the GT911) is enough to reject
/// that without adding perceptible tap latency.
///
/// `GT911_MIN_RELIABLE_TAP_MS` is *not* reusable as this window: that
/// constant is a floor on how long a human tap lasts / how long the asleep
/// poll gap may be, not a bounce filter — using it here would add ~100 ms of
/// press latency to every tap and discard any tap shorter than it, the
/// opposite of that constant's purpose. The reuse that does fit is
/// [`CHSC6X_MAX_POLL_GAP_MS`] below.
pub const CHSC6X_MIN_PRESS_STABLE_MS: u64 = 20;

/// How long a press must be unobserved before [`Chsc6xDebouncer::poll_silence`]
/// infers the release the INT line never delivered.
///
/// Same value, and same reasoning, as the GT911 driver's private
/// `SILENCE_RELEASE_DEBOUNCE_MS` (`firmware/src/ui/touch.rs`): comfortably
/// longer than the controller's native report interval plus bus jitter, and
/// well under the human perception of release lag. It cannot simply alias
/// that constant — it is private to the firmware crate's hardware half, and
/// it describes different silicon — so it is declared here, kept numerically
/// equal so the two drivers do not diverge in feel, and cross-referenced in
/// both directions.
pub const CHSC6X_RELEASE_SILENCE_MS: u64 = 40;

/// Maximum poll gap that still guarantees a human tap is observable, in
/// milliseconds — **aliased** from [`GT911_MIN_RELIABLE_TAP_MS`] rather
/// than re-declared.
///
/// The CHSC6x shares the GT911's decisive property: it does **not queue**
/// events. A tap whose whole press-then-release cycle happens between two
/// polls is lost outright by the controller, not merely delayed by this
/// module. That is the same failure mode the GT911 floor exists to bound,
/// with the same human-tap timescale, so the same number applies — aliasing
/// it means a future change to the GT911 floor automatically applies here
/// too (pinned by
/// `poll_gap_floor_is_the_gt911_constant_and_dominates_the_windows`).
pub const CHSC6X_MAX_POLL_GAP_MS: u64 = GT911_MIN_RELIABLE_TAP_MS;

/// Timing knobs for [`Chsc6xDebouncer`]. Defaults are
/// [`CHSC6X_MIN_PRESS_STABLE_MS`] / [`CHSC6X_RELEASE_SILENCE_MS`]; they are
/// fields (not just constants) so a bring-up run can shorten the press
/// window and see whether a suspect panel is simply chattering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xDebounceConfig {
    /// Continuous-contact time before a press is reported.
    pub press_stable_ms: u64,
    /// Silence time after which an unreported release is inferred.
    pub release_silence_ms: u64,
}

impl Default for Chsc6xDebounceConfig {
    fn default() -> Self {
        Self {
            press_stable_ms: CHSC6X_MIN_PRESS_STABLE_MS,
            release_silence_ms: CHSC6X_RELEASE_SILENCE_MS,
        }
    }
}

/// A debounced gesture event, in **raw** controller coordinates.
///
/// Raw rather than screen coordinates on purpose: the caller owns the single
/// [`Chsc6xTransform`] (one `let` at the top of its poll loop) and this event
/// carries what the wire said, so correcting the orientation later is a
/// transform-config change, not a change at every call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xEvent {
    /// Which gesture transition this is — the same [`TouchKind`] the GT911
    /// path dispatches, so a future driver can feed the existing UI with no
    /// new event type.
    pub kind: TouchKind,
    /// Raw controller coordinates: current for `Pressed`/`Moved`, last known
    /// for `Released`.
    pub raw: (u16, u16),
}

#[derive(Clone, Copy, Debug)]
struct Contact {
    raw: (u16, u16),
    /// `now_ms` of the first sample of this contact — the stability window's
    /// origin.
    since_ms: u64,
    /// `now_ms` of the most recent `Touched` sample — the silence window's
    /// origin.
    last_seen_ms: u64,
    /// `true` once `Pressed` has been emitted for this contact.
    reported: bool,
}

/// Press-settle / release-by-silence state machine over [`Chsc6xSample`]s.
///
/// Mirrors the GT911 path's intent in `firmware/src/ui/touch.rs::poll_event`:
/// one contact produces exactly one `Pressed`, coordinate changes become
/// `Moved`, and the end of the contact becomes exactly one `Released` —
/// either from an explicit [`Chsc6xSample::Released`] sample (INT line high)
/// or inferred from silence when no sample arrives at all. On top of that it
/// applies the press-stability window described at
/// [`CHSC6X_MIN_PRESS_STABLE_MS`]; the GT911 path needs no such window
/// because its buffer-ready handshake already guarantees whole frames.
///
/// Deliberately not an `impl Iterator`/`poll()` wrapper: the caller's poll
/// cadence (`CHSC6X_MAX_POLL_GAP_MS`) is a hardware-loop concern, not a
/// debounce concern.
#[derive(Clone, Debug)]
pub struct Chsc6xDebouncer {
    config: Chsc6xDebounceConfig,
    contact: Option<Contact>,
}

impl Default for Chsc6xDebouncer {
    fn default() -> Self {
        Self::new()
    }
}

impl Chsc6xDebouncer {
    /// A debouncer with the default windows.
    pub fn new() -> Self {
        Self::with_config(Chsc6xDebounceConfig::default())
    }

    /// A debouncer with explicit windows (bring-up / tests).
    pub fn with_config(config: Chsc6xDebounceConfig) -> Self {
        Self {
            config,
            contact: None,
        }
    }

    /// Current windows.
    pub fn config(&self) -> Chsc6xDebounceConfig {
        self.config
    }

    /// `true` while a contact has been reported (i.e. the UI believes a
    /// finger is down).
    pub fn is_contact_down(&self) -> bool {
        matches!(self.contact, Some(c) if c.reported)
    }

    /// Feed one fresh decoded sample. Returns the gesture event it completed,
    /// if any.
    ///
    /// - A press is only reported once it has been continuously present for
    ///   `press_stable_ms`; before that, samples only advance the candidate.
    /// - A candidate that ends before that window emits **nothing** (that is
    ///   the bounce being rejected).
    /// - An explicit [`Chsc6xSample::Released`] ends a reported contact
    ///   immediately — the INT line deasserting is a real edge, not silence
    ///   (mirrors the GT911's explicit zero-count frame, which also releases
    ///   without waiting for the debounce).
    /// - `now_ms` moving backwards cannot fabricate an event: the windows use
    ///   saturating arithmetic.
    pub fn update(&mut self, now_ms: u64, sample: Chsc6xSample) -> Option<Chsc6xEvent> {
        match sample {
            Chsc6xSample::Touched { x, y } => {
                let raw = (x, y);
                // A first sample only opens a candidate; whether it is
                // reported immediately or has to survive the stability
                // window is decided by the single test below (which is why a
                // `press_stable_ms` of 0 reports on the very first sample).
                let mut contact = self.contact.unwrap_or(Contact {
                    raw,
                    since_ms: now_ms,
                    last_seen_ms: now_ms,
                    reported: false,
                });
                // Monotonic clock in practice; `max` keeps a backwards step
                // from shortening the silence window (which would infer a
                // release out of a held press).
                contact.last_seen_ms = contact.last_seen_ms.max(now_ms);

                let event = if !contact.reported
                    && now_ms.saturating_sub(contact.since_ms) >= self.config.press_stable_ms
                {
                    contact.reported = true;
                    contact.raw = raw;
                    Some(Chsc6xEvent {
                        kind: TouchKind::Pressed,
                        raw,
                    })
                } else if contact.reported && contact.raw != raw {
                    contact.raw = raw;
                    Some(Chsc6xEvent {
                        kind: TouchKind::Moved,
                        raw,
                    })
                } else {
                    None
                };
                self.contact = Some(contact);
                event
            }
            Chsc6xSample::Released => {
                let contact = self.contact.take()?;
                if contact.reported {
                    Some(Chsc6xEvent {
                        kind: TouchKind::Released,
                        raw: contact.raw,
                    })
                } else {
                    // Bounce rejected: the press never became a tap.
                    None
                }
            }
        }
    }

    /// Call even when no fresh sample arrived (e.g. the INT line produced no
    /// new edge, or the caller polls on a timer): infers the release from
    /// `release_silence_ms` of silence since the last `Touched` sample.
    ///
    /// This is the release path the INT line cannot always provide — when a
    /// finger lifts and the controller emits no further edge on this board's
    /// wiring, nothing else would ever end the gesture.
    pub fn poll_silence(&mut self, now_ms: u64) -> Option<Chsc6xEvent> {
        let contact = self.contact?;
        if !silence_implies_release(now_ms, contact.last_seen_ms, self.config.release_silence_ms) {
            return None;
        }
        self.contact = None;
        if contact.reported {
            Some(Chsc6xEvent {
                kind: TouchKind::Released,
                raw: contact.raw,
            })
        } else {
            None
        }
    }
}

// ─── coordinate transform ──────────────────────────────────────────────────

/// How the controller's native axes map onto the landscape UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chsc6xOrientation {
    /// The panel's axes are **swapped and both mirrored** relative to the
    /// landscape UI — Meshtastic's working implementation for this exact
    /// panel:
    ///
    /// ```text
    /// x = (native.1 - 1) - raw_y
    /// y = (native.0 - 1) - raw_x
    /// ```
    ///
    /// With `native == CHSC6X_NATIVE_EXTENT == (240, 320)` that is the
    /// documented `x = 320 - 1 - raw_y`, `y = 240 - 1 - raw_x`.
    #[default]
    SwappedMirrored,
    /// Pass-through (`x = raw_x`, `y = raw_y`). No known panel needs it;
    /// it exists so a bring-up run can log raw and transformed values side
    /// by side and identify the axis assignment without editing this module.
    Identity,
}

/// The one place the raw→screen mapping lives.
///
/// Callers hold ONE of these (constructed once, defaulted, or overridden
/// from config) and call [`Chsc6xTransform::to_screen`] on every raw
/// coordinate; correcting the mapping after hardware bring-up is a change to
/// this value's `orientation`/`native`, never a change at call sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xTransform {
    /// Axis mapping.
    pub orientation: Chsc6xOrientation,
    /// The controller's native extent — `(max_raw_x + 1, max_raw_y + 1)`,
    /// i.e. the *inclusive* maximum is `native.0 - 1` / `native.1 - 1`.
    ///
    /// Parameterised (rather than fixed to [`CHSC6X_NATIVE_EXTENT`]) because
    /// it is exactly what the module doc's byte-width ambiguity changes: an
    /// 8-bit report may span `0..=255` and need `(240, 256)`, while a 12-bit
    /// report spans `0..=319` and needs `(240, 320)`.
    pub native: (u16, u16),
}

impl Default for Chsc6xTransform {
    fn default() -> Self {
        Self {
            orientation: Chsc6xOrientation::default(),
            native: CHSC6X_NATIVE_EXTENT,
        }
    }
}

impl Chsc6xTransform {
    /// Build a transform from an explicit orientation and native extent.
    pub const fn new(orientation: Chsc6xOrientation, native: (u16, u16)) -> Self {
        Self {
            orientation,
            native,
        }
    }

    /// The UI extent this transform produces (the native extent with its axes
    /// swapped, for [`Chsc6xOrientation::SwappedMirrored`]).
    pub const fn screen_extent(&self) -> (u16, u16) {
        match self.orientation {
            Chsc6xOrientation::SwappedMirrored => (self.native.1, self.native.0),
            Chsc6xOrientation::Identity => self.native,
        }
    }

    /// Map raw controller coordinates to UI pixel coordinates.
    ///
    /// # Off-by-one
    ///
    /// The `- 1` is Meshtastic's working formula for this panel and encodes
    /// the assumption that a raw coordinate is an *inclusive* pixel index
    /// (raw `0` = first pixel, raw `native.1 - 1` = last pixel) and that the
    /// UI draws inclusive `0..=319` / `0..=239`. If a bring-up run shows the
    /// whole image offset by exactly one pixel at one edge, or a one-pixel
    /// band that no raw coordinate can reach, the fix is the arithmetic
    /// here — nowhere else.
    ///
    /// # Edge clamp
    ///
    /// Results are clamped into the screen rect rather than returned raw: a
    /// 12-bit report decoded against a 240-wide native extent (or plain bus
    /// garbage) would otherwise yield negative or screen-sized-exceeded
    /// coordinates. A UI must never be handed a coordinate outside its own
    /// rect, so an out-of-range sample pins to the nearest edge instead.
    /// That makes an edge slide indistinguishable from an out-of-range
    /// sample *in the transformed value*, which is why the untransformed raw
    /// value travels separately in [`Chsc6xReport::raw_xy`] /
    /// [`Chsc6xEvent::raw`] — log both during bring-up.
    pub fn to_screen(&self, raw: (u16, u16)) -> (i32, i32) {
        let (nx, ny) = self.native;
        let (max_x, max_y) = (nx.saturating_sub(1), ny.saturating_sub(1));
        let (x, y) = match self.orientation {
            Chsc6xOrientation::SwappedMirrored => {
                (max_y as i32 - raw.1 as i32, max_x as i32 - raw.0 as i32)
            }
            Chsc6xOrientation::Identity => (raw.0 as i32, raw.1 as i32),
        };
        // Clamp against the orientation's own output extent (swapped for
        // `SwappedMirrored`, native for `Identity`) — not against `native`
        // directly, which would clip a swapped mapping one axis early.
        let (screen_w, screen_h) = self.screen_extent();
        (
            x.clamp(0, screen_w.saturating_sub(1) as i32),
            y.clamp(0, screen_h.saturating_sub(1) as i32),
        )
    }

    /// Inverse of [`Chsc6xTransform::to_screen`], for tests, log round-trips
    /// and (later) hit-testing screen coordinates back to raw ones.
    ///
    /// Deliberately NOT a copy of `to_screen`'s arithmetic: the mapping is a
    /// transpose plus a mirror per axis, and a transpose is only its own
    /// inverse in a SQUARE rect. With `native == (240, 320)` the two maxima
    /// differ (`239` vs `319`), so feeding a screen coordinate back through
    /// `to_screen` shifts it by `319 - 239 = 80` px. Hence the inverse
    /// subtracts screen x from the native-Y maximum and screen y from the
    /// native-X maximum — the round-trip tests
    /// (`transform_round_trips_all_four_corners_and_the_centre`) pin that,
    /// so a future corrected mapping cannot leave this half stale.
    pub fn from_screen(&self, screen: (i32, i32)) -> (u16, u16) {
        let (nx, ny) = self.native;
        let (max_x, max_y) = (nx.saturating_sub(1), ny.saturating_sub(1));
        // Screen x is the native y axis (and vice versa), so the inverse
        // subtracts from the OPPOSITE maximum. Saturating: `from_screen`
        // accepts arbitrary `i32`s, including `i32::MIN` (a caller bug, but
        // not a panic).
        let (raw_x, raw_y) = match self.orientation {
            Chsc6xOrientation::SwappedMirrored => (
                (max_x as i32).saturating_sub(screen.1),
                (max_y as i32).saturating_sub(screen.0),
            ),
            Chsc6xOrientation::Identity => (screen.0, screen.1),
        };
        (
            raw_x.clamp(0, max_x as i32) as u16,
            raw_y.clamp(0, max_y as i32) as u16,
        )
    }
}

/// The documented default mapping, as a free function: raw controller
/// coordinates + native extent → landscape UI pixels.
///
/// Equivalent to `Chsc6xTransform::new(Chsc6xOrientation::SwappedMirrored,
/// native).to_screen(raw)` (pinned by a test). Prefer
/// [`Chsc6xTransform`] in driver code — it keeps the orientation/native
/// choice in one value instead of threaded through every call.
pub fn to_screen(raw: (u16, u16), native: (u16, u16)) -> (i32, i32) {
    Chsc6xTransform::new(Chsc6xOrientation::SwappedMirrored, native).to_screen(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic LCG — the crate has no `rand` dev-dependency and adding
    /// one for a no-panic fuzz test is not worth it.
    struct Lcg(u64);

    impl Lcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as u32
        }

        fn next_u8(&mut self) -> u8 {
            (self.next_u32() >> 8) as u8
        }

        fn next_usize(&mut self, modulo: usize) -> usize {
            (self.next_u32() as usize) % modulo
        }
    }

    /// A 5-byte burst for the 8-bit layout.
    fn burst8(press: u8, x: u8, y: u8) -> [u8; CHSC6X_READ_LEN] {
        [press, 0x00, x, 0x00, y]
    }

    /// A 6-byte burst for the 12-bit layout.
    fn burst12(press: u8, x: u16, y: u16) -> [u8; CHSC6X_READ_LEN_12BIT] {
        let [x_lo, x_hi] = x.to_le_bytes();
        let [y_lo, y_hi] = y.to_le_bytes();
        [press, 0x00, x_lo, x_hi, y_lo, y_hi]
    }

    fn decode8(buf: &[u8], int_asserted: bool) -> Chsc6xReport {
        decode_sample(buf, Chsc6xEncoding::Bits8, int_asserted).expect("8-bit burst must decode")
    }

    fn decode12(buf: &[u8], int_asserted: bool) -> Chsc6xReport {
        decode_sample(buf, Chsc6xEncoding::Bits12Le, int_asserted)
            .expect("12-bit burst must decode")
    }

    // ── decode: release / press ──────────────────────────────────────────

    #[test]
    fn zero_press_byte_is_released() {
        let r = decode8(&burst8(0x00, 0x12, 0x34), false);
        assert_eq!(r.sample, Chsc6xSample::Released);
        assert_eq!(r.press_byte, 0x00);
        assert!(!r.int_asserted);
        assert!(!r.signals_disagree());
    }

    #[test]
    fn zero_press_byte_is_released_even_with_int_asserted() {
        // Documented asymmetric policy (see `contact_asserted`): INT low but
        // no contact byte is NOT promoted to a touch — a phantom coordinate
        // is worse than a lost tap. The disagreement stays visible, which is
        // what a bring-up run keys on if hardware turns out to need the
        // other policy.
        let r = decode8(&burst8(0x00, 0x12, 0x34), true);
        assert_eq!(r.sample, Chsc6xSample::Released);
        assert_eq!(r.raw_xy, (0x12, 0x34));
        assert!(
            r.signals_disagree(),
            "INT low + press byte 0 must be flagged for bring-up logging"
        );
    }

    #[test]
    fn int_deasserted_vetoes_a_press_byte() {
        // The required conflict case: press byte says down, INT line high.
        // INT is the more reliable signal, so this resolves to Released.
        let r = decode8(&burst8(0x01, 0x78, 0xC8), false);
        assert_eq!(r.sample, Chsc6xSample::Released);
        assert_eq!(r.press_byte, 0x01, "the disputed byte is kept verbatim");
        assert!(!r.int_asserted);
        assert!(r.signals_disagree());
    }

    #[test]
    fn int_asserted_and_press_byte_is_touched() {
        let r = decode8(&burst8(0x01, 0x78, 0xC8), true);
        assert_eq!(r.sample, Chsc6xSample::Touched { x: 120, y: 200 });
        assert_eq!(r.raw_xy, (120, 200));
        assert!(!r.signals_disagree());
    }

    #[test]
    fn any_non_zero_press_byte_counts_as_pressed() {
        // Byte [0] is a touch COUNT on most of this controller family; only
        // zero means up.
        for press in [0x01u8, 0x02, 0x03, 0x7F, 0xFF] {
            let r = decode8(&burst8(press, 1, 2), true);
            assert_eq!(
                r.sample,
                Chsc6xSample::Touched { x: 1, y: 2 },
                "press byte 0x{:02X} must be treated as a contact",
                press
            );
        }
    }

    #[test]
    fn default_encoding_is_8_bit() {
        assert_eq!(Chsc6xEncoding::default(), Chsc6xEncoding::Bits8);
        assert_eq!(Chsc6xEncoding::Bits8.read_len(), 5);
        assert_eq!(Chsc6xEncoding::Bits8.max_raw(), 255);
        assert_eq!(Chsc6xEncoding::Bits12Le.read_len(), 6);
        assert_eq!(Chsc6xEncoding::Bits12Le.max_raw(), 0x0FFF);
        assert_eq!(CHSC6X_MAX_READ_LEN, CHSC6X_READ_LEN_12BIT);
    }

    // ── decode: byte widths ──────────────────────────────────────────────

    #[test]
    fn bits8_reads_bytes_2_and_4_and_ignores_1_and_3() {
        // Byte [1] / [3] are NOT high bytes in the 8-bit layout — a burst
        // full of 0xFF there must not leak into the coordinates.
        let buf = [0x01, 0xFF, 0x40, 0xFF, 0x80];
        assert_eq!(
            decode8(&buf, true).sample,
            Chsc6xSample::Touched { x: 0x40, y: 0x80 }
        );
    }

    #[test]
    fn bits8_corners_and_centre() {
        let cases = [
            ((0x00, 0x00), Chsc6xSample::Touched { x: 0, y: 0 }),
            ((0xFF, 0x00), Chsc6xSample::Touched { x: 255, y: 0 }),
            ((0x00, 0xFF), Chsc6xSample::Touched { x: 0, y: 255 }),
            ((0xFF, 0xFF), Chsc6xSample::Touched { x: 255, y: 255 }),
            ((0x78, 0x80), Chsc6xSample::Touched { x: 120, y: 128 }),
        ];
        for ((x, y), expected) in cases {
            let r = decode8(&burst8(0x01, x, y), true);
            assert_eq!(r.sample, expected, "raw ({}, {})", x, y);
            assert_eq!(r.raw_xy, (x as u16, y as u16));
        }
    }

    #[test]
    fn bits12_reads_little_endian_pairs() {
        let r = decode12(&burst12(0x01, 0x0123, 0x01AB), true);
        assert_eq!(
            r.sample,
            Chsc6xSample::Touched {
                x: 0x0123,
                y: 0x01AB
            }
        );
        assert_eq!(r.raw_slice(), &burst12(0x01, 0x0123, 0x01AB)[..]);
    }

    #[test]
    fn bits12_masks_to_twelve_bits() {
        // The upper nibble of the high byte belongs to other fields; it must
        // not widen the coordinate.
        let buf = [0x01, 0x00, 0xFF, 0x0F, 0x34, 0x12];
        let r = decode12(&buf, true);
        assert_eq!(
            r.sample,
            Chsc6xSample::Touched {
                x: 0x0FFF,
                y: 0x0234
            }
        );
    }

    #[test]
    fn bits12_corners_of_the_panel_extent() {
        // 240x320 native portrait: the four panel corners in raw 12-bit
        // space (inclusive maxima 239 / 319).
        let cases = [
            ((0u16, 0u16), Chsc6xSample::Touched { x: 0, y: 0 }),
            ((239, 0), Chsc6xSample::Touched { x: 239, y: 0 }),
            ((0, 319), Chsc6xSample::Touched { x: 0, y: 319 }),
            ((239, 319), Chsc6xSample::Touched { x: 239, y: 319 }),
            ((120, 160), Chsc6xSample::Touched { x: 120, y: 160 }),
        ];
        for ((x, y), expected) in cases {
            assert_eq!(decode12(&burst12(1, x, y), true).sample, expected);
        }
    }

    #[test]
    fn bits12_records_six_raw_bytes() {
        let buf = burst12(0x01, 0x0123, 0x01AB);
        let r = decode12(&buf, true);
        assert_eq!(r.encoding, Chsc6xEncoding::Bits12Le);
        assert_eq!(r.raw_len, 6);
        assert_eq!(r.raw_slice(), &buf[..]);
    }

    // ── decode: buffer handling ──────────────────────────────────────────

    #[test]
    fn empty_buffer_is_a_typed_error() {
        assert_eq!(
            decode_sample(&[], Chsc6xEncoding::Bits8, true),
            Err(Chsc6xDecodeError::ShortBuffer {
                got: 0,
                expected: 5
            })
        );
        assert_eq!(
            decode_sample(&[], Chsc6xEncoding::Bits12Le, true),
            Err(Chsc6xDecodeError::ShortBuffer {
                got: 0,
                expected: 6
            })
        );
    }

    #[test]
    fn truncated_buffers_are_typed_errors() {
        for len in 1..CHSC6X_READ_LEN {
            let buf = vec![0x01u8; len];
            assert_eq!(
                decode_sample(&buf, Chsc6xEncoding::Bits8, true),
                Err(Chsc6xDecodeError::ShortBuffer {
                    got: len,
                    expected: 5
                })
            );
        }
    }

    #[test]
    fn bits12_needs_six_bytes_so_a_5_byte_read_is_short() {
        // The exact trap this config exists to make visible: a 12-bit Y
        // cannot be read from the 5-byte burst every other driver performs.
        assert_eq!(
            decode_sample(&burst8(0x01, 1, 2), Chsc6xEncoding::Bits12Le, true),
            Err(Chsc6xDecodeError::ShortBuffer {
                got: 5,
                expected: 6
            })
        );
    }

    #[test]
    fn six_byte_diagnostic_read_must_be_decoded_as_bits12_not_bits8() {
        // Pins the module doc's bring-up instruction ("decode a 6-byte read
        // as Bits12Le, never Bits8"). Strictness is the deliberate choice
        // here: tolerating the extra byte would make the diagnostic
        // convenient but would equally tolerate a wrong-register or
        // off-by-one-length transaction, whose first N bytes decode into
        // perfectly plausible coordinates — the silent-wrong-axis failure
        // this whole module exists to de-risk. A typed error at bring-up is
        // loud and costs one line; a tolerated misread is invisible.
        //
        // 6-byte read with the high bytes zero: identical digits to the
        // 8-bit interpretation, so the diagnostic loses nothing.
        let zero_high = [0x01u8, 0x00, 0x78, 0x00, 0xC8, 0x00];
        assert_eq!(
            decode_sample(&zero_high, Chsc6xEncoding::Bits8, true),
            Err(Chsc6xDecodeError::LongBuffer {
                got: 6,
                expected: 5
            }),
            "a 6-byte diagnostic read must fail loudly under Bits8"
        );
        assert_eq!(
            decode12(&zero_high, true).raw_xy,
            (120, 200),
            "decoded as Bits12Le it reports the same X/Y an 8-bit read would"
        );

        // 6-byte read with non-zero high bytes: same Bits8 rejection, and
        // the Bits12Le pair interpretation is the signal being looked for.
        let high_set = [0x01u8, 0x00, 0x10, 0x01, 0x20, 0x01];
        assert_eq!(
            decode_sample(&high_set, Chsc6xEncoding::Bits8, true),
            Err(Chsc6xDecodeError::LongBuffer {
                got: 6,
                expected: 5
            })
        );
        let pair = decode12(&high_set, true);
        assert_eq!(pair.raw_xy, (0x0110, 0x0120));
        assert_eq!(pair.raw_slice(), &high_set[..]);
        assert!(
            pair.raw_xy.0 > 255 && pair.raw_xy.1 > 255,
            "X fits 8 bits, Y does not — this pair reading is what the bring-up \
             run looks for when Y is supposed to span 0..=319"
        );
    }

    #[test]
    fn over_long_buffers_are_typed_errors_not_truncated_reads() {
        let six = [0x01u8, 0, 1, 0, 2, 0];
        assert_eq!(
            decode_sample(&six, Chsc6xEncoding::Bits8, true),
            Err(Chsc6xDecodeError::LongBuffer {
                got: 6,
                expected: 5
            })
        );
        assert_eq!(
            decode_sample(&[0x01u8; 64], Chsc6xEncoding::Bits12Le, true),
            Err(Chsc6xDecodeError::LongBuffer {
                got: 64,
                expected: 6
            })
        );
    }

    #[test]
    fn decode_errors_display_and_implement_error() {
        let short = Chsc6xDecodeError::ShortBuffer {
            got: 3,
            expected: 5,
        };
        let long = Chsc6xDecodeError::LongBuffer {
            got: 9,
            expected: 5,
        };
        assert!(short.to_string().contains("truncated"));
        assert!(long.to_string().contains("over-long"));
        // Usable through `?`-into-`anyhow`/`Box<dyn Error>` in the future
        // hardware half.
        let _boxed: Box<dyn std::error::Error> = Box::new(short);
    }

    #[test]
    fn report_display_carries_int_press_encoding_and_every_raw_byte() {
        let buf = burst8(0x01, 0x78, 0xC8);
        let line = decode8(&buf, true).to_string();
        assert!(line.contains("int=asserted"), "{}", line);
        assert!(line.contains("press=0x01"), "{}", line);
        assert!(line.contains("enc=bits8"), "{}", line);
        assert!(line.contains("touched(120,200)"), "{}", line);
        for byte in buf {
            assert!(
                line.contains(&format!("{:02X}", byte)),
                "{} must appear in {}",
                byte,
                line
            );
        }

        let released = decode8(&burst8(0x00, 0, 0), false).to_string();
        assert!(released.contains("int=released"), "{}", released);
        assert!(released.contains("sample=released"), "{}", released);

        let twelve = decode12(&burst12(0x01, 0x0123, 0x01AB), true).to_string();
        assert!(twelve.contains("enc=bits12le"), "{}", twelve);
        assert!(twelve.contains("touched(291,427)"), "{}", twelve);
    }

    // ── fuzz / property ─────────────────────────────────────────────────

    #[test]
    fn random_buffers_never_panic_and_decode_only_at_the_exact_length() {
        let mut rng = Lcg(0x5EED_6C35_0000_0001);
        for round in 0..2_000 {
            let len = rng.next_usize(CHSC6X_MAX_READ_LEN + 4);
            let mut buf = [0u8; CHSC6X_MAX_READ_LEN + 3];
            for byte in buf.iter_mut() {
                *byte = rng.next_u8();
            }
            let int_asserted = rng.next_u8() & 1 == 1;
            let slice = &buf[..len];
            for encoding in [Chsc6xEncoding::Bits8, Chsc6xEncoding::Bits12Le] {
                match decode_sample(slice, encoding, int_asserted) {
                    Ok(report) => {
                        assert_eq!(
                            len,
                            encoding.read_len(),
                            "round {}: a {}-byte buffer must not decode as {}",
                            round,
                            len,
                            encoding.as_str()
                        );
                        assert_eq!(report.raw_slice(), slice);
                        assert_eq!(report.raw_len, encoding.read_len());
                        if let Chsc6xSample::Touched { x, y } = report.sample {
                            assert!(x <= encoding.max_raw(), "x={} out of range", x);
                            assert!(y <= encoding.max_raw(), "y={} out of range", y);
                        }
                    }
                    Err(_) => assert_ne!(
                        len,
                        encoding.read_len(),
                        "round {}: an exactly-sized buffer must decode",
                        round
                    ),
                }
            }
        }
    }

    #[test]
    fn random_touches_map_into_the_screen_rect() {
        let mut rng = Lcg(0xC0FF_EE00_1234_5678);
        let t = Chsc6xTransform::default();
        for _ in 0..5_000 {
            let raw = (rng.next_u32() as u16, rng.next_u32() as u16);
            let (x, y) = t.to_screen(raw);
            assert!(
                (0..UI_SCREEN_EXTENT.0 as i32).contains(&x),
                "raw {:?} gave x={} outside 0..{}",
                raw,
                x,
                UI_SCREEN_EXTENT.0
            );
            assert!(
                (0..UI_SCREEN_EXTENT.1 as i32).contains(&y),
                "raw {:?} gave y={} outside 0..{}",
                raw,
                y,
                UI_SCREEN_EXTENT.1
            );
            // The inverse of a clamped result is always a valid raw value.
            let back = t.from_screen((x, y));
            assert!(back.0 < CHSC6X_NATIVE_EXTENT.0);
            assert!(back.1 < CHSC6X_NATIVE_EXTENT.1);
        }
    }

    #[test]
    fn random_screen_points_clamp_without_panicking() {
        let mut rng = Lcg(0x1234_ABCD_0000_9876);
        let t = Chsc6xTransform::default();
        for _ in 0..2_000 {
            let screen = (rng.next_u32() as i32, rng.next_u32() as i32);
            let raw = t.from_screen(screen);
            assert!(raw.0 < CHSC6X_NATIVE_EXTENT.0);
            assert!(raw.1 < CHSC6X_NATIVE_EXTENT.1);
            let negative = (-(rng.next_u32() as i32), -(rng.next_u32() as i32));
            let raw = t.from_screen(negative);
            assert!(raw.0 < CHSC6X_NATIVE_EXTENT.0);
            assert!(raw.1 < CHSC6X_NATIVE_EXTENT.1);
        }
    }

    // ── transform ──────────────────────────────────────────────────────

    #[test]
    fn all_four_raw_corners_land_on_the_expected_screen_corners() {
        // Native portrait (240x320); raw inclusive maxima (239, 319).
        let cases = [
            // raw (0,0) = the native panel's first pixel -> screen (319, 239)
            ((0u16, 0u16), (319, 239)),
            // raw (239,0) -> screen (319, 0)
            ((239, 0), (319, 0)),
            // raw (0,319) -> screen (0, 239)
            ((0, 319), (0, 239)),
            // raw (239,319) -> screen (0, 0)
            ((239, 319), (0, 0)),
        ];
        for (raw, expected) in cases {
            assert_eq!(
                to_screen(raw, CHSC6X_NATIVE_EXTENT),
                expected,
                "raw {:?}",
                raw
            );
            assert_eq!(
                Chsc6xTransform::default().to_screen(raw),
                expected,
                "default transform must match the free function"
            );
        }
    }

    #[test]
    fn centre_maps_to_the_screen_centre() {
        // 320x240 has an even extent, so the exact centre falls between
        // pixels; raw (120, 160) — the native panel's midpoint — maps to the
        // closest integer pixel (159, 119), i.e. floor of (319/2, 239/2).
        assert_eq!(
            to_screen((120, 160), CHSC6X_NATIVE_EXTENT),
            (159, 119),
            "x = 320 - 1 - 160, y = 240 - 1 - 120"
        );
        let t = Chsc6xTransform::default();
        assert_eq!(t.screen_extent(), UI_SCREEN_EXTENT);
        assert_eq!(t.screen_extent(), (320, 240));
    }

    #[test]
    fn transform_round_trips_all_four_corners_and_the_centre() {
        let t = Chsc6xTransform::default();
        for screen in [(0, 0), (319, 0), (0, 239), (319, 239), (159, 119)] {
            let raw = t.from_screen(screen);
            assert_eq!(
                t.to_screen(raw),
                screen,
                "screen {:?} -> raw {:?} must map back",
                screen,
                raw
            );
        }
        // ... and the same round trip starting from raw coordinates.
        for raw in [(0u16, 0u16), (239, 0), (0, 319), (239, 319), (120, 160)] {
            let screen = t.to_screen(raw);
            assert_eq!(
                t.from_screen(screen),
                raw,
                "raw {:?} -> screen {:?} must map back",
                raw,
                screen
            );
        }
    }

    #[test]
    fn out_of_range_raw_clamps_to_the_nearest_edge() {
        let t = Chsc6xTransform::default();
        // A 12-bit sample decoded against the 240x320 native extent, and
        // plain garbage above the native maxima: both pin to an edge rather
        // than escaping the screen rect.
        assert_eq!(t.to_screen((4095, 4095)), (0, 0));
        assert_eq!(t.to_screen((240, 320)), (0, 0));
        assert_eq!(t.to_screen((65535, 65535)), (0, 0));
        assert_eq!(t.to_screen((0, 0)), (319, 239));
        // One past the last valid raw row pins to the same edge as the last
        // valid row.
        assert_eq!(t.to_screen((239, 319)), t.to_screen((239, 320)));
    }

    #[test]
    fn identity_orientation_passes_coordinates_through() {
        let t = Chsc6xTransform::new(Chsc6xOrientation::Identity, UI_SCREEN_EXTENT);
        assert_eq!(t.to_screen((0, 0)), (0, 0));
        assert_eq!(t.to_screen((319, 239)), (319, 239));
        assert_eq!(t.to_screen((400, 400)), (319, 239), "still clamped");
        assert_eq!(t.from_screen((100, 50)), (100, 50));
        assert_eq!(t.screen_extent(), UI_SCREEN_EXTENT);
    }

    #[test]
    fn transform_screen_extent_swaps_only_when_swapped() {
        assert_eq!(
            Chsc6xTransform::default().screen_extent(),
            (CHSC6X_NATIVE_EXTENT.1, CHSC6X_NATIVE_EXTENT.0)
        );
        assert_eq!(UI_SCREEN_EXTENT, (320, 240));
    }

    #[test]
    fn degenerate_native_extent_never_panics() {
        // A zero/garbage native extent must clamp to (0,0), not underflow.
        for native in [(0u16, 0u16), (0, 320), (240, 0), (1, 1)] {
            let t = Chsc6xTransform::new(Chsc6xOrientation::SwappedMirrored, native);
            let _ = t.to_screen((0, 0));
            let _ = t.to_screen((u16::MAX, u16::MAX));
            let _ = t.from_screen((i32::MAX, i32::MIN));
        }
    }

    #[test]
    fn free_function_matches_the_default_transform() {
        let t = Chsc6xTransform::default();
        for raw in [(0u16, 0u16), (1, 2), (120, 160), (239, 319), (300, 400)] {
            assert_eq!(
                to_screen(raw, CHSC6X_NATIVE_EXTENT),
                t.to_screen(raw),
                "raw {:?}",
                raw
            );
        }
    }

    // ── debounce / settle ──────────────────────────────────────────────

    fn at(x: u16, y: u16) -> Chsc6xSample {
        Chsc6xSample::Touched { x, y }
    }

    #[test]
    fn a_press_must_be_stable_before_it_is_reported() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(1_000, at(10, 20)), None);
        assert!(!d.is_contact_down());
        assert_eq!(d.update(1_010, at(10, 20)), None, "10ms < 20ms window");
        assert!(!d.is_contact_down());
        assert_eq!(
            d.update(1_020, at(10, 20)),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (10, 20)
            }),
            "20ms of continuous contact reports the press"
        );
        assert!(d.is_contact_down());
    }

    #[test]
    fn a_bounce_shorter_than_the_stability_window_is_dropped_entirely() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(0, at(1, 2)), None);
        assert_eq!(d.update(5, Chsc6xSample::Released), None, "5ms bounce");
        assert!(!d.is_contact_down());
        // A real press afterwards still works, i.e. the bounce left no
        // state behind.
        assert_eq!(d.update(100, at(3, 4)), None);
        assert_eq!(
            d.update(120, at(3, 4)),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (3, 4)
            })
        );
    }

    #[test]
    fn a_full_tap_is_exactly_one_pressed_then_one_released() {
        let mut d = Chsc6xDebouncer::new();
        let mut events = Vec::new();
        for (t, sample) in [
            (0, at(50, 60)),
            (20, at(50, 60)),
            (40, at(50, 60)),
            (80, Chsc6xSample::Released),
            (100, Chsc6xSample::Released),
        ] {
            if let Some(e) = d.update(t, sample) {
                events.push(e);
            }
        }
        assert_eq!(
            events,
            vec![
                Chsc6xEvent {
                    kind: TouchKind::Pressed,
                    raw: (50, 60)
                },
                Chsc6xEvent {
                    kind: TouchKind::Released,
                    raw: (50, 60)
                },
            ]
        );
        assert!(!d.is_contact_down());
    }

    #[test]
    fn held_contact_reports_moves_only_when_the_position_changes() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(0, at(10, 10)), None);
        assert_eq!(
            d.update(20, at(10, 10)),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (10, 10)
            })
        );
        assert_eq!(d.update(30, at(10, 10)), None, "same position = no event");
        assert_eq!(
            d.update(40, at(11, 10)),
            Some(Chsc6xEvent {
                kind: TouchKind::Moved,
                raw: (11, 10)
            })
        );
        assert_eq!(
            d.update(50, Chsc6xSample::Released),
            Some(Chsc6xEvent {
                kind: TouchKind::Released,
                raw: (11, 10)
            }),
            "release reports the last known position"
        );
    }

    #[test]
    fn release_without_a_preceding_press_is_silent() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(0, Chsc6xSample::Released), None);
        assert_eq!(d.update(1_000, Chsc6xSample::Released), None);
        assert_eq!(d.poll_silence(2_000), None);
    }

    #[test]
    fn silence_infers_the_release_the_int_line_never_delivered() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(0, at(7, 8)), None);
        assert_eq!(
            d.update(20, at(7, 8)),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (7, 8)
            })
        );
        // No further sample at all (no INT edge): only the silence timer can
        // end the gesture. 39ms after the last contact is still inside the
        // window...
        assert_eq!(d.poll_silence(59), None);
        // ...40ms is not.
        assert_eq!(
            d.poll_silence(60),
            Some(Chsc6xEvent {
                kind: TouchKind::Released,
                raw: (7, 8)
            })
        );
        assert!(!d.is_contact_down());
        assert_eq!(d.poll_silence(1_000), None, "release is emitted once");
    }

    #[test]
    fn silence_drops_an_unreported_candidate_without_an_event() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(0, at(1, 1)), None);
        assert_eq!(
            d.poll_silence(40),
            None,
            "a press that never stabilised must not produce a Released"
        );
        assert!(!d.is_contact_down());
    }

    #[test]
    fn backwards_clock_cannot_fabricate_events() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(1_000, at(5, 5)), None);
        assert_eq!(
            d.update(1_020, at(5, 5)),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (5, 5)
            })
        );
        // Clock steps backwards: the silence check must saturate, and a fresh
        // sample must not shorten the stability origin for a LATER contact.
        assert_eq!(d.poll_silence(10), None);
        assert!(d.is_contact_down());
        assert_eq!(d.update(5, at(5, 5)), None, "still held, same position");
        assert!(d.is_contact_down());
    }

    #[test]
    fn zero_stability_window_reports_the_press_immediately() {
        let mut d = Chsc6xDebouncer::with_config(Chsc6xDebounceConfig {
            press_stable_ms: 0,
            release_silence_ms: 0,
        });
        assert_eq!(
            d.update(0, at(2, 3)),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (2, 3)
            }),
            "window 0 means the first sample is already stable"
        );
        assert_eq!(d.config().press_stable_ms, 0);
    }

    #[test]
    fn int_driven_decode_sample_releases_a_held_contact_end_to_end() {
        // Deliverables 1+3 together: a burst whose press byte says down
        // while INT has gone high decodes to Released, and feeding that to
        // the debouncer ends the gesture.
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(
            d.update(0, decode8(&burst8(0x01, 0x10, 0x20), true).sample),
            None
        );
        assert_eq!(
            d.update(20, decode8(&burst8(0x01, 0x10, 0x20), true).sample),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (16, 32)
            })
        );
        // Same press byte, INT now high (finger lifted).
        let released = decode8(&burst8(0x01, 0x10, 0x20), false);
        assert_eq!(released.sample, Chsc6xSample::Released);
        assert_eq!(
            d.update(40, released.sample),
            Some(Chsc6xEvent {
                kind: TouchKind::Released,
                raw: (16, 32)
            })
        );
    }

    #[test]
    fn poll_gap_floor_is_the_gt911_constant_and_dominates_the_windows() {
        // The alias must be the GT911 floor itself, not a copy that can
        // drift.
        assert_eq!(CHSC6X_MAX_POLL_GAP_MS, GT911_MIN_RELIABLE_TAP_MS);
        // And both debounce windows must fit inside one poll gap, so a single
        // poll period can never hide a whole stable press or a whole release
        // window.
        let config = Chsc6xDebounceConfig::default();
        assert!(config.press_stable_ms < CHSC6X_MAX_POLL_GAP_MS);
        assert!(
            config.press_stable_ms + config.release_silence_ms < CHSC6X_MAX_POLL_GAP_MS,
            "press + release windows ({}ms) must fit inside one {}-ms poll gap",
            config.press_stable_ms + config.release_silence_ms,
            CHSC6X_MAX_POLL_GAP_MS
        );
    }
}
