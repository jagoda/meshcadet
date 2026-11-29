// SPDX-License-Identifier: GPL-3.0-only
//! CHSC6x capacitive touch controller — pure wire decode, rotation transform,
//! and tap debounce for the Heltec V4 expansion kit's touch panel.
//!
//! This module is deliberately the **pure, host-testable half** of that
//! driver: no I2C transport, no GPIO/INT ownership, no `esp-idf`, no Slint.
//! The hardware half (register write, 16-byte burst read, address probe)
//! stays out of this crate entirely — exactly the `firmware-core` split
//! described in `docs/adr/0005-firmware-core-extraction.md`. Everything here
//! is a function of bytes and a millisecond clock, so the rotation question
//! below can be argued about under `cargo test` before any panel exists.
//!
//! # The protocol
//!
//! Settled from upstream source, not from the widely-copied summaries:
//! Heltec Quency-D's `chsc6x.cpp` (the implementation Meshtastic pins) and,
//! independently, Zephyr's `drivers/input/input_chsc6x.c` (CHSC6540 path),
//! which agree on every field offset below.
//!
//! - 7-bit I2C address [`CHSC6X_I2C_ADDR`] (`0x2E`), with variants ACKing at
//!   `0x15` and `0x14` — probe [`CHSC6X_PROBE_ADDRS`] **in order** and then
//!   use the address that ACKed for every subsequent read. (Upstream had a
//!   bug where the probe passed at `0x15` while reads kept going to `0x2E`;
//!   this module has no opinion on the bus, but it documents the trap.)
//! - One read per poll: **16 bytes** from register [`CHSC6X_REG_STATUS`]
//!   (`0x00`), addressed with a **one-byte register pointer** (not the
//!   GT911's two-byte big-endian register address).
//! - `point_num = b[2] & 0x07`, up to [`CHSC6X_MAX_POINTS`] (= 2).
//! - Per-point stride [`CHSC6X_POINT_STRIDE`] (= 6) bytes, point 0 at
//!   `[3..7]`, point 1 at `[9..13]`:
//!
//!   | Byte | Meaning |
//!   |------|---------|
//!   | `b[base + 0]` | `flag = b >> 4` (high nibble), X bits 11:8 in the low nibble; a point with `(b & 0xC0) == 0xC0` is **skipped** |
//!   | `b[base + 1]` | X bits 7:0 |
//!   | `b[base + 2]` | `id = b >> 4` (high nibble), Y bits 11:8 in the low nibble |
//!   | `b[base + 3]` | Y bits 7:0 |
//!
//!   i.e. `x = ((b[base] & 0x0F) << 8) | b[base + 1]` and
//!   `y = ((b[base + 2] & 0x0F) << 8) | b[base + 3]` — **big-endian /
//!   high-nibble-first**, 12 bits per axis.
//! - Event flags: [`CHSC6X_FLAG_DOWN`] (`0`), [`CHSC6X_FLAG_UP`] (`4`),
//!   [`CHSC6X_FLAG_CONTACT`] (`8`).
//! - **Units are native panel pixels**: `raw_x ∈ [0, 239]`,
//!   `raw_y ∈ [0, 319]`, scale factor 1.0. Do **not** divide, shift or
//!   rescale — see [`CHSC6X_NATIVE_EXTENT`] and the transform section.
//! - **No contact is signalled twice**: `point_num == 0` means no contact,
//!   and an all-`0x00` or all-`0xFF` frame is a bus/frame error
//!   ([`Chsc6xDecodeError::DegenerateFrame`]). Both are no-contact; the
//!   second one matters because the naive 0xFF decode yields a perfectly
//!   plausible `(4095, 4095)` that must never reach the UI.
//! - The **INT line is unused upstream** (`TOUCH_INT_PIN = -1`): the driver
//!   polls on an 8 ms period with ~2 ms of blocking read per poll. INT is
//!   therefore an *optional* observation here — [`Chsc6xReport::int_asserted`]
//!   exists for bring-up logging and can never change a decoded result
//!   (`decode_sample` does not take it).
//!
//! ## The 5-byte / 8-bit layout is NOT this panel
//!
//! Many drivers read 5 bytes and take X from `[2]` and Y from `[4]` as single
//! bytes (max 255) — which cannot address this panel's 320-px Y axis at all.
//! That reading is wrong for this silicon: the frame is 16 bytes and both
//! axes are 12-bit big-endian pairs. It is deliberately not offered as a
//! configuration variant: keeping a layout that silently cannot address a
//! fifth of the screen is how a bring-up loses a day. If another panel needs
//! it, add a variant with its own tests.
//!
//! # Coordinate transform
//!
//! Raw coordinates are native portrait (240 × 320). The UI frame follows the
//! board's orientation policy: landscape (320 × 240) on the T-Deck and for the
//! Heltec's Compose screen, portrait (240 × 320) everywhere else on the
//! Heltec. A rotation transform is therefore required — [`Chsc6xRotation`]
//! carries the four WADA formulas (`applyPointRotation`,
//! `HeltecV4CapTouch.cpp:116-160`), parameterised by the ACTIVE orientation via
//! [`ui_rotation_for`]. BOTH selections are measured by the four-corner tap
//! test: landscape ([`CHSC6X_LANDSCAPE_UI_ROTATION`], `Deg270`) as this driver
//! shipped, and portrait ([`CHSC6X_PORTRAIT_UI_ROTATION`], `Deg0`) after the
//! half-turn guess was measured to be exactly 180° wrong (see that constant's
//! doc). Neither is derived at runtime from the display driver's own (stale)
//! orientation accessors.
//!
//! ### The transform runs in exactly ONE stage
//!
//! [`Chsc6xTransform`] maps raw coordinates to logical ones in *this* driver,
//! which is why the UI's dispatch stage must not map them again. Whether the
//! driver or the dispatch stage owns the mapping is a **board fact** —
//! [`TouchTransformStage`] names the two possible owners and
//! `BoardVariant::touch_transform_stage` picks one per board. Applying it at
//! both stages is not a no-op: the mappings compose into a net rotation (see
//! that enum's doc).
//!
//! ## Bring-up diagnostic and acceptance criterion
//!
//! Log one [`Chsc6xReport`] per poll (its [`fmt::Display`] prints the point
//! count, every point's `flag`/`id`/raw `x`/`y`, the sample and all 16 raw
//! bytes), the transformed `(lx, ly)`, and the selected rotation, e.g.
//!
//! ```text
//! chsc6x num=1 int=unobserved enc=bits12be sample=touched(120,200)
//!   p0={flag=0 id=0 xy=(120,200)} p1={flag=0 id=0 xy=(0,0) inactive}
//!   raw=[00 00 01 00 78 00 00 C8 00 00 00 00 00 00 00 00]
//! ```
//!
//! The driver also logs the active transform once per boot, e.g.
//! `chsc6x transform: rotation=Deg0 native=(240, 320) screen=(240, 320)`.
//! That line is built by [`Chsc6xTransform::log_line`] so its `screen` field
//! is exactly the extent [`Chsc6xTransform::screen_extent`] produces
//! (portrait `(240, 320)`, landscape `(320, 240)`) — a fact pinned by a host
//! test, because a number printed here is a number a later debugging session
//! will trust.
//!
//! Then run the **4-corner tap test**: tap all four corners of the *visible
//! landscape UI* and check each transformed point lands within a few pixels
//! of `(0,0)`, `(319,0)`, `(0,239)`, `(319,239)`. That is the acceptance
//! criterion for the whole module — if exactly one axis is reversed, or the
//! image is rotated 90°, the selected [`Chsc6xRotation`] is wrong; if a
//! coordinate is off by one pixel at an edge, the `- 1` in the formulas is
//! the thing to revisit; if `point_num` stays 0 while tapping, the frame
//! offsets or the read length are wrong (log all 16 bytes to see it).
//!
//! # What is deliberately NOT here
//!
//! No I2C traits (`embedded-hal` or otherwise), no register writes, no INT
//! GPIO/ISR plumbing, no UI wiring. `firmware/src/ui/touch.rs` (the GT911
//! driver) and the `UiRuntime` dispatch path are untouched by this module.

use std::fmt;

use crate::ui::orientation::Orientation;

// `TouchKind` (the gesture kind the UI already dispatches) and
// `silence_implies_release` (the existing release-by-silence predicate) are
// reused rather than duplicated: the CHSC6x debouncer below answers exactly
// the same questions the GT911 path answers. `GT911_MIN_RELIABLE_TAP_MS` is
// aliased, not re-declared — see `CHSC6X_MAX_POLL_GAP_MS`.
use crate::ui::touch::{silence_implies_release, TouchKind, GT911_MIN_RELIABLE_TAP_MS};

// ─── wire-level constants ───────────────────────────────────────────────────

/// 7-bit I2C address of the CHSC6x — the first address to probe.
pub const CHSC6X_I2C_ADDR: u8 = 0x2E;

/// Second probe address: some CHSC6x variants ACK here instead of `0x2E`.
pub const CHSC6X_I2C_ADDR_ALT1: u8 = 0x15;

/// Third probe address: further variants ACK here.
pub const CHSC6X_I2C_ADDR_ALT2: u8 = 0x14;

/// Probe order, tried first-to-last. **Reads must use the address that
/// ACKed**, not always the first entry: upstream shipped a bug where the
/// probe succeeded at `0x15` while every subsequent read stayed addressed to
/// `0x2E`, so the controller appeared dead (`-OS_ERROR`) after a successful
/// probe.
pub const CHSC6X_PROBE_ADDRS: [u8; 3] =
    [CHSC6X_I2C_ADDR, CHSC6X_I2C_ADDR_ALT1, CHSC6X_I2C_ADDR_ALT2];

/// Register the status burst starts at (`0x00`).
///
/// There is no status/clear handshake on this controller: the whole state is
/// the 16-byte burst read itself, re-read per poll.
pub const CHSC6X_REG_STATUS: u8 = 0x00;

/// Bytes of the register-pointer transaction: **one**, not the GT911's two
/// (big-endian) register-address bytes.
pub const CHSC6X_REG_PTR_LEN: usize = 1;

/// Length of one poll's read. Strictly 16: a shorter read is a truncated
/// burst, a longer one is a mis-sized transaction — both are typed errors.
pub const CHSC6X_READ_LEN: usize = 16;

/// Byte index of the point count within the burst.
pub const CHSC6X_IDX_POINT_NUM: usize = 2;

/// Bits of `b[2]` that carry the point count; the rest are not part of it.
pub const CHSC6X_POINT_NUM_MASK: u8 = 0x07;

/// Number of touch points the frame can carry (upstream
/// `CHSC6X_MAX_POINTS_NUM`).
pub const CHSC6X_MAX_POINTS: usize = 2;

/// Per-point stride within the 16-byte burst.
pub const CHSC6X_POINT_STRIDE: usize = 6;

/// Offset of point 0's first byte; point `i` starts at
/// [`point_offset`]`(i)` = `3 + 6 * i`.
pub const CHSC6X_POINT0_OFFSET: usize = 3;

/// A point whose first byte has both of these bits set is **skipped** —
/// i.e. `(b[base] & CHSC6X_SKIP_MASK) == CHSC6X_SKIP_MASK`.
pub const CHSC6X_SKIP_MASK: u8 = 0xC0;

/// Event flag value for "finger down".
pub const CHSC6X_FLAG_DOWN: u8 = 0x0;

/// Event flag value for "finger up" — an explicit lift report for that point.
pub const CHSC6X_FLAG_UP: u8 = 0x4;

/// Event flag value for "in contact".
pub const CHSC6X_FLAG_CONTACT: u8 = 0x8;

/// The controller's **native** (portrait) extent, i.e. `raw_x` spans
/// `0..=239` and `raw_y` spans `0..=319`.
///
/// These raw values ARE panel pixels at scale 1.0 — there is no
/// normalisation or rescaling to undo (unlike the 5-byte/8-bit reading that
/// this module deliberately does not implement).
pub const CHSC6X_NATIVE_EXTENT: (u16, u16) = (240, 320);

/// The landscape UI's extent — what [`Chsc6xRotation`]'s 90°/270° cases
/// produce from [`CHSC6X_NATIVE_EXTENT`].
pub const UI_SCREEN_EXTENT: (u16, u16) = (320, 240);

/// First byte of point `index` within the burst.
///
/// `index` must be `< CHSC6X_MAX_POINTS`; the result is always in bounds for
/// a [`CHSC6X_READ_LEN`]-byte buffer.
pub const fn point_offset(index: usize) -> usize {
    CHSC6X_POINT0_OFFSET + index * CHSC6X_POINT_STRIDE
}

// ─── frame layout ──────────────────────────────────────────────────────────

/// The frame layout this module decodes.
///
/// One variant today — the 16-byte, 12-bit-big-endian-pair layout that both
/// upstream implementations actually use. It stays an enum (rather than being
/// implicit) so a differently-wired panel can add its own layout **with its
/// own tests**, instead of a flag quietly changing the meaning of every
/// offset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chsc6xEncoding {
    /// 16-byte burst, `point_num = b[2] & 0x07`, up to two 6-byte points at
    /// `[3..7]` and `[9..13]`, each axis a 12-bit big-endian/high-nibble-first
    /// value. The only layout this panel speaks.
    #[default]
    Bits12Be,
}

impl Chsc6xEncoding {
    /// Exact number of bytes one poll must supply for this layout.
    pub const fn read_len(self) -> usize {
        match self {
            Chsc6xEncoding::Bits12Be => CHSC6X_READ_LEN,
        }
    }

    /// Largest raw value one axis of this layout can express (12 bits).
    pub const fn max_raw(self) -> u16 {
        match self {
            Chsc6xEncoding::Bits12Be => 0x0FFF,
        }
    }

    /// Short stable tag for bring-up log lines (see [`Chsc6xReport`]'s
    /// `Display`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Chsc6xEncoding::Bits12Be => "bits12be",
        }
    }
}

/// One decoded touch point, **including** points that must be skipped.
///
/// Skipped points are decoded and kept on purpose: bring-up needs to see
/// what the controller said about every point slot, not just the usable
/// ones. Use [`Chsc6xReport::active_points`] for the ones a driver should
/// act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xPoint {
    /// Point slot: `0` or `1`.
    pub index: u8,
    /// `b[base] >> 4` — [`CHSC6X_FLAG_DOWN`]/[`CHSC6X_FLAG_UP`]/
    /// [`CHSC6X_FLAG_CONTACT`] are the documented values.
    pub flag: u8,
    /// `b[base + 2] >> 4` — track id.
    pub id: u8,
    /// `(b[base] & CHSC6X_SKIP_MASK) == CHSC6X_SKIP_MASK` — the controller
    /// marked this slot as not-a-real-point.
    pub skipped: bool,
    /// Raw X in native panel pixels (`0..=239` on this panel).
    pub x: u16,
    /// Raw Y in native panel pixels (`0..=319` on this panel).
    pub y: u16,
}

impl Chsc6xPoint {
    /// `true` when this point reports an explicit lift.
    pub fn is_up(&self) -> bool {
        self.flag == CHSC6X_FLAG_UP
    }

    /// `true` when this slot is inside `point_num` **and** not skip-marked —
    /// i.e. when this is a point a driver should look at.
    pub fn is_active(&self, point_num: u8) -> bool {
        !self.skipped && self.index < point_num
    }
}

/// What one frame says about contact, reduced to the single primary point
/// the debouncer consumes.
///
/// The full multi-point evidence lives in [`Chsc6xReport`]; this is the
/// "which point does the UI follow" view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chsc6xSample {
    /// A contact is present (see [`Chsc6xReport::sample`] for how the
    /// primary point is chosen).
    Touched { x: u16, y: u16 },
    /// No contact — `point_num == 0`, every point skipped, or the only
    /// active point reported a lift.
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

/// Everything one decoded poll saw: all 16 raw bytes, the point count, both
/// point slots (with `flag`/`id`/`skipped`), and an optional INT observation.
// Designed to be logged verbatim during bring-up — see the module doc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xReport {
    /// The layout this frame was decoded with.
    pub encoding: Chsc6xEncoding,
    /// `b[2] & 0x07`, verbatim (a >2 count is kept as evidence; only the two
    /// slots the frame can physically hold are decoded).
    pub point_num: u8,
    /// Both point slots, always decoded, even when inactive/skipped.
    pub points: [Chsc6xPoint; CHSC6X_MAX_POINTS],
    /// All 16 bytes, exactly as read.
    pub raw: [u8; CHSC6X_READ_LEN],
    /// Optional INT-line observation (`true` = line LOW/asserted). `None`
    /// when the caller does not watch INT — which never changes the decoded
    /// result, because [`decode_sample`] does not take this value.
    pub int_asserted: Option<bool>,
}

impl Chsc6xReport {
    /// The raw burst (all 16 bytes).
    pub fn raw_slice(&self) -> &[u8] {
        &self.raw
    }

    /// The point slots a driver should consider: inside `point_num` and not
    /// skip-marked, in slot order.
    pub fn active_points(&self) -> impl Iterator<Item = &Chsc6xPoint> {
        self.points.iter().filter(|p| p.is_active(self.point_num))
    }

    /// The primary point: the first active slot that is not an explicit
    /// lift. A second finger's evidence is never discarded — it is in
    /// [`Chsc6xReport::points`] / [`Chsc6xReport::active_points`].
    pub fn primary_point(&self) -> Option<&Chsc6xPoint> {
        self.active_points().find(|p| !p.is_up())
    }

    /// Reduce this frame to the single sample the debouncer consumes.
    ///
    /// - Primary (first non-lift active) point → [`Chsc6xSample::Touched`].
    /// - No such point, but an active slot reported a lift → `Released`
    ///   (a real lift report, not silence).
    /// - Nothing active at all (`point_num == 0`, all skipped) → `Released`.
    pub fn sample(&self) -> Chsc6xSample {
        match self.primary_point() {
            Some(p) => Chsc6xSample::Touched { x: p.x, y: p.y },
            None => Chsc6xSample::Released,
        }
    }

    /// Attach an INT-line observation for logging. Pure: cannot alter
    /// `points`, `point_num`, `raw` or [`Chsc6xReport::sample`].
    pub fn with_int_asserted(mut self, int_asserted: Option<bool>) -> Self {
        self.int_asserted = int_asserted;
        self
    }
}

impl fmt::Display for Chsc6xReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let int = match self.int_asserted {
            Some(true) => "asserted",
            Some(false) => "released",
            None => "unobserved",
        };
        write!(
            f,
            "chsc6x num={} int={} enc={} sample={}",
            self.point_num,
            int,
            self.encoding.as_str(),
            self.sample(),
        )?;
        for p in &self.points {
            write!(
                f,
                " p{}={{flag={} id={} xy=({},{})",
                p.index, p.flag, p.id, p.x, p.y
            )?;
            if p.skipped {
                f.write_str(" skip")?;
            }
            if p.index >= self.point_num {
                f.write_str(" inactive")?;
            }
            if p.is_up() {
                f.write_str(" up")?;
            }
            f.write_str("}")?;
        }
        f.write_str(" raw=[")?;
        for (i, byte) in self.raw.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{:02X}", byte)?;
        }
        f.write_str("]")
    }
}

/// Typed decode failure — a bad read is reported, never indexed past and
/// never panicked on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chsc6xDecodeError {
    /// Fewer bytes than the layout needs (a truncated I2C read).
    ShortBuffer {
        /// Bytes actually supplied.
        got: usize,
        /// Bytes the layout needs (`encoding.read_len()`).
        expected: usize,
    },
    /// More bytes than the layout's fixed read — a mis-sized transaction.
    /// Rejected rather than ignored: silently decoding the first N bytes of a
    /// longer buffer is exactly how a wrong-register read turns into
    /// plausible-looking coordinates.
    LongBuffer {
        /// Bytes actually supplied.
        got: usize,
        /// Bytes the layout expects (`encoding.read_len()`).
        expected: usize,
    },
    /// A frame with no real data: every byte `0x00` (nothing driving the
    /// bus) or every byte `0xFF` (an uninitialised/failed read). Upstream
    /// returns `-OS_ERROR` for these. Callers must treat them as **no
    /// contact** — the `0xFF` frame in particular decodes to a believable
    /// `(4095, 4095)` if the check is skipped, which must never reach the
    /// UI as a touch.
    DegenerateFrame {
        /// `true` for the all-`0xFF` frame, `false` for all-`0x00`.
        all_ones: bool,
    },
}

impl fmt::Display for Chsc6xDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Chsc6xDecodeError::ShortBuffer { got, expected } => write!(
                f,
                "chsc6x read truncated: got {} byte(s), layout needs {}",
                got, expected
            ),
            Chsc6xDecodeError::LongBuffer { got, expected } => write!(
                f,
                "chsc6x read over-long: got {} byte(s), layout expects exactly {}",
                got, expected
            ),
            Chsc6xDecodeError::DegenerateFrame { all_ones: true } => {
                f.write_str("chsc6x frame is all 0xFF (no real data; treat as no contact)")
            }
            Chsc6xDecodeError::DegenerateFrame { all_ones: false } => {
                f.write_str("chsc6x frame is all 0x00 (no real data; treat as no contact)")
            }
        }
    }
}

impl std::error::Error for Chsc6xDecodeError {}

/// Decode one 16-byte status burst.
///
/// Pure: no I2C, no clock, no GPIO, and **no INT line** — the INT signal is
/// unused upstream (the driver polls) and, by construction here, cannot
/// influence a decoded result; attach an observation afterwards with
/// [`Chsc6xReport::with_int_asserted`] if you want it in the log.
///
/// Returns [`Chsc6xDecodeError`] for any buffer whose length is not exactly
/// `encoding.read_len()` (16), and for the degenerate all-`0x00`/all-`0xFF`
/// frames. `point_num == 0` is **not** an error — it is the normal no-contact
/// frame. Never panics on any input, including empty and garbage buffers.
pub fn decode_sample(
    buf: &[u8],
    encoding: Chsc6xEncoding,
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

    // Degenerate frames first: `0xFF` decodes to a perfectly plausible
    // (4095, 4095), and `0x00` decodes to (0, 0) with point_num 0 — both are
    // "nothing real", and both must be visible as such rather than as a
    // no-contact that looks like a valid frame.
    if buf.iter().all(|&b| b == 0x00) {
        return Err(Chsc6xDecodeError::DegenerateFrame { all_ones: false });
    }
    if buf.iter().all(|&b| b == 0xFF) {
        return Err(Chsc6xDecodeError::DegenerateFrame { all_ones: true });
    }

    let point_num = buf[CHSC6X_IDX_POINT_NUM] & CHSC6X_POINT_NUM_MASK;

    let mut points = [Chsc6xPoint {
        index: 0,
        flag: 0,
        id: 0,
        skipped: false,
        x: 0,
        y: 0,
    }; CHSC6X_MAX_POINTS];
    for (i, slot) in points.iter_mut().enumerate() {
        let base = point_offset(i);
        // High nibble of the first byte is the event flag, its low nibble is
        // X bits 11:8. Same split for the third byte and Y.
        let flag = buf[base] >> 4;
        let x = (((buf[base] & 0x0F) as u16) << 8) | buf[base + 1] as u16;
        let y = (((buf[base + 2] & 0x0F) as u16) << 8) | buf[base + 3] as u16;
        let id = buf[base + 2] >> 4;
        *slot = Chsc6xPoint {
            index: i as u8,
            flag,
            id,
            skipped: (buf[base] & CHSC6X_SKIP_MASK) == CHSC6X_SKIP_MASK,
            x,
            y,
        };
    }

    let mut raw = [0u8; CHSC6X_READ_LEN];
    raw.copy_from_slice(buf);

    Ok(Chsc6xReport {
        encoding,
        point_num,
        points,
        raw,
        int_asserted: None,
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
/// The CHSC6x has no ready/clear register: every poll is a live read, so a
/// contact landing or rolling off near a panel edge can chatter for a frame
/// or two and a single frame taken exactly at contact can carry a garbage
/// coordinate. Upstream polls on an **8 ms** period, so 20 ms is two to
/// three consecutive reports — enough to reject that without adding
/// perceptible tap latency, and far below the 100 ms human-tap scale.
///
/// `GT911_MIN_RELIABLE_TAP_MS` is *not* reusable as this window: that
/// constant is a floor on how long a human tap lasts / how long the asleep
/// poll gap may be, not a bounce filter — using it here would add ~100 ms of
/// press latency to every tap and discard any tap shorter than it, the
/// opposite of that constant's purpose. The reuse that does fit is
/// [`CHSC6X_MAX_POLL_GAP_MS`] below.
pub const CHSC6X_MIN_PRESS_STABLE_MS: u64 = 20;

/// How long a press must be unobserved before [`Chsc6xDebouncer::poll_silence`]
/// infers the release the frame never delivered.
///
/// Same value, and same reasoning, as the GT911 driver's private
/// `SILENCE_RELEASE_DEBOUNCE_MS` (`firmware/src/ui/touch.rs`): comfortably
/// above upstream's 8 ms poll period plus I2C jitter (~2 ms per blocking
/// read), and well under the human perception of release lag. It cannot
/// simply alias that constant — it is private to the firmware crate's
/// hardware half, and it describes different silicon — so it is declared
/// here, kept numerically equal so the two drivers do not diverge in feel,
/// and cross-referenced in both directions.
pub const CHSC6X_RELEASE_SILENCE_MS: u64 = 40;

/// Maximum poll gap that still guarantees a human tap is observable, in
/// milliseconds — **aliased** from [`GT911_MIN_RELIABLE_TAP_MS`] rather than
/// re-declared.
///
/// The CHSC6x shares the GT911's decisive property: the frame is a snapshot,
/// not a queue, so a tap whose whole press-then-release cycle happens between
/// two polls is lost outright by the controller, not merely delayed by this
/// module. That is the same failure mode the GT911 floor exists to bound,
/// with the same human-tap timescale, so the same number applies — aliasing
/// it means a future change to the GT911 floor automatically applies here too
/// (pinned by `poll_gap_floor_is_the_gt911_constant_and_dominates_the_windows`).
pub const CHSC6X_MAX_POLL_GAP_MS: u64 = GT911_MIN_RELIABLE_TAP_MS;

/// Timing knobs for [`Chsc6xDebouncer`]. Defaults are
/// [`CHSC6X_MIN_PRESS_STABLE_MS`] / [`CHSC6X_RELEASE_SILENCE_MS`]; they are
/// fields (not just constants) so a bring-up run can shorten the press window
/// and see whether a suspect panel is simply chattering.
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
/// carries what the wire said, so correcting the rotation later is a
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
/// either from a frame that reports a lift (`point_num == 0` or an explicit
/// [`CHSC6X_FLAG_UP`] point) or inferred from silence when no frame arrives
/// at all. On top of that it applies the press-stability window described at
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

    /// Feed one fresh sample — normally [`Chsc6xReport::sample`] of a decoded
    /// frame. Returns the gesture event it completed, if any.
    ///
    /// - A press is only reported once it has been continuously present for
    ///   `press_stable_ms`; before that, samples only advance the candidate.
    /// - A candidate that ends before that window emits **nothing** (that is
    ///   the bounce being rejected).
    /// - An explicit [`Chsc6xSample::Released`] ends a reported contact
    ///   immediately — a lift frame is a real event, not silence (mirrors the
    ///   GT911's explicit zero-count frame, which also releases without
    ///   waiting for the debounce).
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

    /// Call even when no fresh frame arrived (e.g. the caller polls on a
    /// timer): infers the release from `release_silence_ms` of silence since
    /// the last `Touched` sample.
    ///
    /// This is the release path a snapshot frame cannot always provide — if
    /// a poll is skipped or a lift frame is missed entirely, nothing else
    /// would ever end the gesture.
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

/// The four rotation formulas from the hardware-verified WADA implementation
/// (`applyPointRotation`, `HeltecV4CapTouch.cpp:116-160`).
///
/// `W` = [`Chsc6xTransform::native`]`.0` (240 on this panel) and `H` =
/// [`Chsc6xTransform::native`]`.1` (320), so `px`/`py` are the raw portrait
/// coordinates and `lx`/`ly` the UI coordinates:
///
/// | Variant | Formula | Output extent |
/// |---------|---------|---------------|
/// | [`Chsc6xRotation::Deg0`] | `lx = px`, `ly = py` | `W × H` (portrait) |
/// | [`Chsc6xRotation::Deg90`] | `lx = (H-1) - py`, `ly = px` | `H × W` (landscape) |
/// | [`Chsc6xRotation::Deg180`] | `lx = (W-1) - px`, `ly = (H-1) - py` | `W × H` (portrait) |
/// | [`Chsc6xRotation::Deg270`] | `lx = py`, `ly = (W-1) - px` | `H × W` (landscape) |
///
/// # These are named by FORMULA, and the display rotation is NOT the
/// # variant name
///
/// The raw frame is already **180° off** the panel's rotation-0 MADCTL
/// baseline, so a landscape display uses the "+180" case: a display at
/// 90° selects [`Chsc6xRotation::Deg270`], and a display at 270° selects
/// [`Chsc6xRotation::Deg90`]. That is why [`CHSC6X_UI_ROTATION`] exists as a
/// named, hardware-verified constant instead of being computed from the
/// display driver's rotation at runtime.
///
/// The **portrait** frame is the measured counter-example to reading that
/// offset as universal: its display rotation is `Deg0` and the selected
/// formula is [`Chsc6xRotation::Deg0`] (identity), not the `Deg180` the
/// "+180" arithmetic suggests — see [`CHSC6X_PORTRAIT_UI_ROTATION`] for the
/// four-corner tap test that settled it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chsc6xRotation {
    /// Identity: `lx = px`, `ly = py`. Portrait output.
    Deg0,
    /// `lx = (H-1) - py`, `ly = px`. Landscape output.
    Deg90,
    /// `lx = (W-1) - px`, `ly = (H-1) - py`. Portrait output.
    Deg180,
    /// `lx = py`, `ly = (W-1) - px`. Landscape output.
    Deg270,
}

impl Default for Chsc6xRotation {
    /// Defaults to the verify-on-hardware selection, never to a
    /// mathematical "no rotation": see [`CHSC6X_UI_ROTATION`].
    fn default() -> Self {
        CHSC6X_UI_ROTATION
    }
}

/// The **landscape** frame's rotation case — the `[IN-TREE]`,
/// hardware-verified value this panel has shipped with.
///
/// `Deg270` is the current best evidence, from two independent angles:
///
/// - The firmware drives this class of display at `mipidsi::Rotation::Deg90`
///   (`firmware/src/ui/display.rs`) for the landscape frame, i.e. a 320 × 240
///   logical surface, and because the controller's raw frame is 180° off the
///   rotation-0 MADCTL baseline, a 90° display selects the 270 formula.
/// - That formula is *identical* to the transform this repo already ships
///   and has verified for its GT911-on-the-same-display-rotation path
///   (`firmware/src/ui/platform.rs::dispatch_touch`): `lx = raw_y`,
///   `ly = (240 - 1) - raw_x` — the same two lines this variant expands to
///   (pinned by `deg90_display_selects_the_deg270_formula`).
///
/// Note this is **not** Meshtastic's mapping for this panel
/// (`(319 - py, 239 - px)`, i.e. what you get when a 180°-off baseline is
/// composed with a *different* MADCTL convention). Meshtastic's mapping is
/// not the same function as any of the four cases above (they necessarily
/// agree at a couple of points — the raw and UI corners overlap — but
/// disagree everywhere else), which is exactly why the rotation is declared
/// here as a checked constant rather than copied from another project's
/// driver.
pub const CHSC6X_LANDSCAPE_UI_ROTATION: Chsc6xRotation = Chsc6xRotation::Deg270;

/// Backwards-compatible alias for the landscape constant. Existing callers
/// and docs name this value directly; the orientation selector
/// ([`ui_rotation_for`]) is the path new code should take.
pub const CHSC6X_UI_ROTATION: Chsc6xRotation = CHSC6X_LANDSCAPE_UI_ROTATION;

/// The **portrait** frame's rotation case — measured `Deg0` (identity).
///
/// Provenance: the four-corner tap test was run in BOTH frames on the same
/// powered board, the measured Heltec **R2** TFT kit (the panel/touch kit
/// these constants target). Landscape was correct under `Deg270` (see
/// [`CHSC6X_LANDSCAPE_UI_ROTATION`], verified separately). In portrait under
/// the previous `Deg180` guess, a tap on the visual top-left activated the
/// diagonally opposite target — exactly a 180° error, i.e. one step around
/// the four cases — so the measured selection is this identity case. The
/// confirmation run after flashing must show every tap landing on the item
/// touched, in both frames.
///
/// The `Deg180` guess carried [`CHSC6X_UI_ROTATION`]'s 180° MADCTL-baseline
/// reasoning across frames (portrait display `Deg0` ⇒ the "+180" formula).
/// The tap test falsified that extrapolation: the offset that selects
/// `Deg270` in landscape does not apply in portrait. Do not re-derive
/// `Deg180` from it.
pub const CHSC6X_PORTRAIT_UI_ROTATION: Chsc6xRotation = Chsc6xRotation::Deg0;

/// Select the touch rotation formula for the ACTIVE UI orientation.
///
/// This replaces a fixed `const` at the driver's transform construction: the
/// same driver now follows the frame the display is actually in, so a
/// navigation to/from landscape Compose does not leave touch mapped to the
/// previous frame. Both arms are measured by the four-corner tap test —
/// `Deg270` in landscape, `Deg0` in portrait — see each constant's doc.
pub const fn ui_rotation_for(orientation: Orientation) -> Chsc6xRotation {
    match orientation {
        Orientation::Portrait => CHSC6X_PORTRAIT_UI_ROTATION,
        Orientation::Landscape => CHSC6X_LANDSCAPE_UI_ROTATION,
    }
}

/// The one place the raw→UI mapping lives.
///
/// Callers hold ONE of these (constructed once, defaulted, or overridden from
/// config) and call [`Chsc6xTransform::to_screen`] on every raw coordinate;
/// correcting a rotation after a hardware tap test is a change to the
/// matching [`ui_rotation_for`] constant, never a change at call sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xTransform {
    /// Which of the four verified formulas applies. See
    /// [`CHSC6X_UI_ROTATION`] for why this is a constant.
    pub rotation: Chsc6xRotation,
    /// The controller's native extent — `(W, H)` = `(max_raw_x + 1,
    /// max_raw_y + 1)`, i.e. the *inclusive* maximum is `W - 1` / `H - 1`.
    ///
    /// Defaults to [`CHSC6X_NATIVE_EXTENT`] (240 × 320), which is what the
    /// controller actually reports at scale 1.0. Parameterised only so a
    /// differently-sized panel (or a test) can state its own.
    pub native: (u16, u16),
}

impl Default for Chsc6xTransform {
    fn default() -> Self {
        Self {
            rotation: CHSC6X_UI_ROTATION,
            native: CHSC6X_NATIVE_EXTENT,
        }
    }
}

impl Chsc6xTransform {
    /// Build a transform from an explicit rotation and native extent.
    pub const fn new(rotation: Chsc6xRotation, native: (u16, u16)) -> Self {
        Self { rotation, native }
    }

    /// Build the transform for the ACTIVE UI orientation.
    ///
    /// The driver calls this whenever the runtime switches frames, so the
    /// transform follows the display instead of staying pinned to the boot
    /// frame. See [`ui_rotation_for`] for the two measured constants.
    pub const fn for_orientation(orientation: Orientation) -> Self {
        Self::new(ui_rotation_for(orientation), CHSC6X_NATIVE_EXTENT)
    }

    /// The UI extent this transform produces: `(W, H)` for the portrait
    /// cases, `(H, W)` for the landscape ones.
    pub const fn screen_extent(&self) -> (u16, u16) {
        match self.rotation {
            Chsc6xRotation::Deg0 | Chsc6xRotation::Deg180 => self.native,
            Chsc6xRotation::Deg90 | Chsc6xRotation::Deg270 => (self.native.1, self.native.0),
        }
    }

    /// The one line the driver logs once per boot: the selected rotation, the
    /// controller's native extent, and the screen extent that rotation
    /// produces.
    ///
    /// Built here rather than from a hand-written argument list at the
    /// `log::info!` call site so the text is host-tested and `screen` cannot
    /// drift from [`Chsc6xTransform::screen_extent`] — in portrait (`Deg0`)
    /// `screen` must repeat the native `(240, 320)`, and in the landscape
    /// cases it must be `(320, 240)`. Someone debugging touch later will read
    /// these numbers as facts, so the exact line is pinned by
    /// `boot_log_line_names_the_native_and_screen_extents`.
    pub fn log_line(&self) -> String {
        let (screen_w, screen_h) = self.screen_extent();
        format!(
            "chsc6x transform: rotation={:?} native=({}, {}) screen=({}, {})",
            self.rotation, self.native.0, self.native.1, screen_w, screen_h,
        )
    }

    /// Map raw controller coordinates to UI pixel coordinates.
    ///
    /// # Off-by-one
    ///
    /// Every mirrored case subtracts from `W - 1` / `H - 1`, encoding the
    /// assumption that a raw coordinate is an *inclusive* pixel index
    /// (`0` = first pixel, `extent - 1` = last) and the same for the UI. If a
    /// bring-up run shows the whole image offset by exactly one pixel at one
    /// edge, or a one-pixel band no raw coordinate can reach, the fix is the
    /// arithmetic here — nowhere else.
    ///
    /// # Edge clamp
    ///
    /// Results are clamped into the screen rect rather than returned raw: a
    /// glitched frame can carry `x`/`y` up to `4095`, which would otherwise
    /// yield negative or out-of-screen coordinates. A UI must never be handed
    /// a coordinate outside its own rect, so an out-of-range sample pins to
    /// the nearest edge. That makes an edge slide indistinguishable from an
    /// out-of-range sample *in the transformed value*, which is why the
    /// untransformed raw value travels separately in
    /// [`Chsc6xReport::points`] / [`Chsc6xEvent::raw`] — log both during
    /// bring-up.
    pub fn to_screen(&self, raw: (u16, u16)) -> (i32, i32) {
        let (w, h) = self.native;
        let (wx, hy) = (w.saturating_sub(1), h.saturating_sub(1));
        let (px, py) = (raw.0 as i32, raw.1 as i32);
        let (lx, ly) = match self.rotation {
            Chsc6xRotation::Deg0 => (px, py),
            Chsc6xRotation::Deg90 => (hy as i32 - py, px),
            Chsc6xRotation::Deg180 => (wx as i32 - px, hy as i32 - py),
            Chsc6xRotation::Deg270 => (py, wx as i32 - px),
        };
        let (screen_w, screen_h) = self.screen_extent();
        (
            lx.clamp(0, screen_w.saturating_sub(1) as i32),
            ly.clamp(0, screen_h.saturating_sub(1) as i32),
        )
    }

    /// Inverse of [`Chsc6xTransform::to_screen`], for tests, log round-trips
    /// and (later) hit-testing UI coordinates back to raw ones.
    ///
    /// Re-derived per rotation rather than assumed: the mappings are not
    /// transposes here, and the two landscape cases are *different* functions
    /// (`Deg90` mirrors Y then swaps, `Deg270` swaps then mirrors Y), so a
    /// copy of `to_screen`'s arithmetic would be wrong for every case but
    /// the identity. The round-trip tests pin all four.
    pub fn from_screen(&self, screen: (i32, i32)) -> (u16, u16) {
        let (w, h) = self.native;
        let (wx, hy) = (w.saturating_sub(1) as i32, h.saturating_sub(1) as i32);
        let (lx, ly) = screen;
        let (px, py) = match self.rotation {
            Chsc6xRotation::Deg0 => (lx, ly),
            // lx = hy - py, ly = px
            Chsc6xRotation::Deg90 => (ly, hy.saturating_sub(lx)),
            // lx = wx - px, ly = hy - py
            Chsc6xRotation::Deg180 => (wx.saturating_sub(lx), hy.saturating_sub(ly)),
            // lx = py, ly = wx - px
            Chsc6xRotation::Deg270 => (wx.saturating_sub(ly), lx),
        };
        (px.clamp(0, wx) as u16, py.clamp(0, hy) as u16)
    }
}

/// The default mapping, as a free function: raw controller coordinates +
/// native extent + rotation → UI pixels.
///
/// Equivalent to `Chsc6xTransform::new(rotation, native).to_screen(raw)`
/// (pinned by a test). Prefer [`Chsc6xTransform`] in driver code — it keeps
/// the rotation/native choice in one value instead of threaded through every
/// call.
pub fn to_screen(raw: (u16, u16), native: (u16, u16), rotation: Chsc6xRotation) -> (i32, i32) {
    Chsc6xTransform::new(rotation, native).to_screen(raw)
}

// ─── dispatch-stage policy: the transform runs exactly ONCE ────────────────

/// The T-Deck Plus GT911's native (portrait) extent — `raw_x ∈ [0, 239]`,
/// `raw_y ∈ [0, 319]`.
///
/// Deliberately its own constant rather than a reuse of
/// [`CHSC6X_NATIVE_EXTENT`]: the two panels are different controllers on
/// different boards that happen to share a portrait extent today, and the
/// platform-stage formula must not silently follow the CHSC6x panel if that
/// panel is ever re-measured. Pinned equal by
/// `gt911_and_chsc6x_native_extents_agree_today`.
pub const GT911_NATIVE_EXTENT: (u16, u16) = (240, 320);

/// **Which stage of the touch pipeline applies the board's raw→logical
/// coordinate transform.**
///
/// There are two stages that could, and exactly one of them must:
///
/// | Stage | What the point is when it reaches the stage | Who transforms |
/// |-------|--------------------------------------------|----------------|
/// | [`TouchTransformStage::Driver`] | the controller's raw frame | the touch driver, before the `TouchEvent` exists |
/// | [`TouchTransformStage::Platform`] | the `TouchEvent` point, still raw native portrait | the UI dispatch stage (`firmware/src/ui/platform.rs::dispatch_touch`) |
///
/// # Why this is a named board fact and not a `cfg` at the call site
///
/// The split is historical as well as architectural, and both halves are
/// deliberate:
///
/// - The **T-Deck Plus**'s GT911 reports native portrait coordinates, so its
///   UI dispatch stage has applied the transform since the first UI commit,
///   verified on hardware. That path is preserved byte for byte (see
///   [`TouchTransformStage::to_logical`]'s `Platform` arm); unifying it with
///   the driver stage would change a hardware-verified path to fix a bug it
///   does not have.
/// - The **Heltec V4 TFT kit**'s CHSC6x driver applies the board's
///   [`Chsc6xTransform`] itself (`firmware/src/ui/touch.rs`), so its
///   `TouchEvent` already carries logical screen coordinates and the dispatch
///   stage must only clamp. The driver rebuilds that transform from the ACTIVE
///   orientation ([`Chsc6xTransform::for_orientation`]) whenever the UI
///   switches frames, so the `Driver` arm's "pass through" contract holds in
///   both frames; only the formula inside the driver changes.
///
/// A new board has to state which stage transforms, and has to state it once:
/// [`BoardVariant::touch_transform_stage`](crate::board::BoardVariant::touch_transform_stage)
/// is the only place that binds this enum to a board.
///
/// # Applying it at both stages is a BUG (this is what happened on the Heltec)
///
/// Composing the two stages is not a no-op and not a transpose: with
/// [`CHSC6X_UI_ROTATION`] (`Deg270`) selected, a raw point `(px, py)` that the
/// driver has already mapped to `(py, 239 − px)` is mapped *again* into
/// `(239 − px, 239 − py)` — a net rotation of the frame, which also collapses
/// the X axis to `0..=239` on a 320-pixel-wide surface. On hardware that looks
/// like "taps land 90° clockwise of the visual target".
/// `heltec_path_is_identity_not_the_composed_double_transform` is the
/// regression test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchTransformStage {
    /// The driver already applied the board's transform; the dispatch stage
    /// passes the point through, clamped to the logical frame.
    Driver,
    /// The driver reports raw native portrait coordinates; the dispatch stage
    /// applies the board's transform (the legacy T-Deck GT911 path).
    Platform,
}

impl TouchTransformStage {
    /// Map one `TouchEvent` point — as the driver handed it over — to the
    /// logical coordinate the UI dispatches.
    ///
    /// `point` is raw native portrait `(x, y)` for [`Self::Platform`] and
    /// already-logical `(x, y)` for [`Self::Driver`]; `logical` is the UI's
    /// logical frame extent (`(320, 240)` on both shipped panels).
    ///
    /// # `Platform` — the T-Deck's GT911 mapping, unchanged
    ///
    /// ```text
    ///   lx = py                          [portrait Y → landscape X]
    ///   ly = (GT911_NATIVE_EXTENT.0 − 1) − px   [portrait X → landscape Y, reversed]
    /// ```
    ///
    /// This is the expression `dispatch_touch` has always used (a `Deg90`
    /// display rotation over a native portrait panel), extracted verbatim, not
    /// re-derived. It is the same mapping as [`Chsc6xRotation::Deg270`]'s
    /// formula, but it is deliberately *not* delegated to
    /// [`Chsc6xTransform::to_screen`]: that also clamps, and this arm must
    /// stay byte-identical to the pre-extraction code, which passed an
    /// out-of-frame `lx` through unchanged (`ly` is bounded by
    /// `saturating_sub` either way).
    ///
    /// # `Driver` — pass through, clamped
    ///
    /// The driver's transform already produced logical coordinates, so this
    /// arm is the identity for in-frame points and pins an out-of-frame one to
    /// the nearest edge. It clamps rather than wraps: a wrapped coordinate is
    /// a *plausible* one (a tap on the opposite edge), and a glitched 12-bit
    /// sample must never reach the UI as a valid-looking tap — see
    /// [`Chsc6xTransform::to_screen`]'s "Edge clamp" section.
    pub const fn to_logical(self, point: (u16, u16), logical: (u16, u16)) -> (i32, i32) {
        match self {
            Self::Driver => (
                clamp_axis(point.0, logical.0),
                clamp_axis(point.1, logical.1),
            ),
            Self::Platform => (
                point.1 as i32,
                (GT911_NATIVE_EXTENT.0.saturating_sub(1)).saturating_sub(point.0) as i32,
            ),
        }
    }
}

/// `value` clamped to `0..=extent − 1` as an `i32` (a `u16` is never
/// negative, so only the upper bound is needed).
///
/// Hand-rolled rather than `i32::clamp` because that is not `const`, and this
/// is the exact bound [`TouchTransformStage::to_logical`] needs.
const fn clamp_axis(value: u16, extent: u16) -> i32 {
    let max = extent.saturating_sub(1) as i32;
    let value = value as i32;
    if value > max {
        max
    } else {
        value
    }
}

// ─── touch calibration diagnostic (`--features diagnostics` only) ──────────
//
// Instrumentation for the Heltec V4 touch-mapping bring-up. The impure half
// (`firmware/src/ui/touch.rs`) owns the console and the driver state; these
// pure pieces turn one driver event plus that state into the exact line the
// owner reads, so the format is pinned by host tests instead of by whichever
// build happened to be flashed.

/// Prefix on every touch-calibration line, so one grep extracts the whole
/// session. Deliberately no timestamp and no ESP-IDF logger prefix — the line
/// is written straight to the console under the same serial-TX lock as the
/// boot board dump, for the same diff/grep reasons documented there.
#[cfg(feature = "diagnostics")]
pub const TOUCH_LOG_PREFIX: &str = "touch: ";

/// How long a press must be held before the calibration summary is printed,
/// in milliseconds. Comfortably longer than a tap, short enough that the
/// owner does not have to keep a finger on the panel.
#[cfg(feature = "diagnostics")]
pub const CHSC6X_LONG_PRESS_SUMMARY_MS: u64 = 1_500;

#[cfg(feature = "diagnostics")]
impl Chsc6xRotation {
    /// Every case, in the order the `candidates=` field prints them.
    pub const ALL: [Self; 4] = [Self::Deg0, Self::Deg90, Self::Deg180, Self::Deg270];

    /// Stable log label. Matches the enum variant name exactly, so a pasted
    /// line can be compared against the source constant without a lookup.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Deg0 => "Deg0",
            Self::Deg90 => "Deg90",
            Self::Deg180 => "Deg180",
            Self::Deg270 => "Deg270",
        }
    }
}

/// Apply **all four** rotation cases to one raw point, in [`Chsc6xRotation::ALL`]
/// order.
///
/// This is the decisive calibration field: a tap on a known physical corner
/// identifies the correct case from a single event, with no second flash.
#[cfg(feature = "diagnostics")]
pub fn all_candidates(native: (u16, u16), raw: (u16, u16)) -> [(Chsc6xRotation, (i32, i32)); 4] {
    Chsc6xRotation::ALL.map(|rotation| {
        (
            rotation,
            Chsc6xTransform::new(rotation, native).to_screen(raw),
        )
    })
}

/// Running min/max of the raw controller coordinates seen since boot.
///
/// An empty accumulator uses `min = u16::MAX` / `max = 0`, so the first
/// [`Chsc6xRawRange::update`] seeds both without a branch; [`reset`]
/// ([`Chsc6xRawRange::reset`]) restores that empty state.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chsc6xRawRange {
    pub min_x: u16,
    pub max_x: u16,
    pub min_y: u16,
    pub max_y: u16,
    /// Number of touch events folded in since the last reset.
    pub events: u32,
}

#[cfg(feature = "diagnostics")]
impl Chsc6xRawRange {
    /// An empty accumulator.
    pub const fn new() -> Self {
        Self {
            min_x: u16::MAX,
            max_x: 0,
            min_y: u16::MAX,
            max_y: 0,
            events: 0,
        }
    }

    /// `true` until the first event is folded in.
    pub const fn is_empty(&self) -> bool {
        self.events == 0
    }

    /// Drop every observation, returning to [`Chsc6xRawRange::new`] state.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Fold one event's raw point into the range. Counts saturate rather than
    /// wrap, so a very long diagnostics session cannot report a small count.
    pub fn update(&mut self, raw: (u16, u16)) {
        self.min_x = self.min_x.min(raw.0);
        self.max_x = self.max_x.max(raw.0);
        self.min_y = self.min_y.min(raw.1);
        self.max_y = self.max_y.max(raw.1);
        self.events = self.events.saturating_add(1);
    }
}

#[cfg(feature = "diagnostics")]
impl Default for Chsc6xRawRange {
    fn default() -> Self {
        Self::new()
    }
}

/// `true` once `now_ms` is at least `threshold_ms` past `press_start_ms`.
/// Saturating, so a backwards clock cannot trigger the summary.
#[cfg(feature = "diagnostics")]
pub const fn long_press_summary_due(press_start_ms: u64, now_ms: u64, threshold_ms: u64) -> bool {
    now_ms.saturating_sub(press_start_ms) >= threshold_ms
}

#[cfg(feature = "diagnostics")]
fn touch_kind_label(kind: TouchKind) -> &'static str {
    match kind {
        TouchKind::Pressed => "pressed",
        TouchKind::Moved => "moved",
        TouchKind::Released => "released",
    }
}

#[cfg(feature = "diagnostics")]
fn push_range(out: &mut String, range: &Chsc6xRawRange) {
    use std::fmt::Write as _;

    if range.is_empty() {
        write!(out, "range=raw_x=none raw_y=none n=0").expect("writing to String cannot fail");
    } else {
        write!(
            out,
            "range=raw_x={}..{} raw_y={}..{} n={}",
            range.min_x, range.max_x, range.min_y, range.max_y, range.events,
        )
        .expect("writing to String cannot fail");
    }
}

/// One line for one driver event: raw coordinates, the selected case, the
/// transformed point, all four candidate transforms, and the running range.
/// The returned string has no trailing newline and no embedded newline — the
/// console half appends exactly one `\n`.
#[cfg(feature = "diagnostics")]
pub fn format_touch_event(
    kind: TouchKind,
    raw: (u16, u16),
    transform: Chsc6xTransform,
    range: &Chsc6xRawRange,
) -> String {
    use std::fmt::Write as _;

    let (screen_x, screen_y) = transform.to_screen(raw);
    let mut out = String::new();
    write!(
        out,
        "{TOUCH_LOG_PREFIX}raw=({},{}) kind={} case={} screen=({},{}) candidates=",
        raw.0,
        raw.1,
        touch_kind_label(kind),
        transform.rotation.label(),
        screen_x,
        screen_y,
    )
    .expect("writing to String cannot fail");
    for (index, (rotation, (x, y))) in all_candidates(transform.native, raw).iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        write!(out, "{}:({},{})", rotation.label(), x, y).expect("writing to String cannot fail");
    }
    out.push(' ');
    push_range(&mut out, range);
    out
}

/// The on-demand summary printed after a long press: the selected case, the
/// accumulated raw range, and the event count, without the owner having to
/// scroll back through the per-event lines.
#[cfg(feature = "diagnostics")]
pub fn format_calibration_summary(transform: Chsc6xTransform, range: &Chsc6xRawRange) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    write!(
        out,
        "{TOUCH_LOG_PREFIX}calibration summary case={} ",
        transform.rotation.label(),
    )
    .expect("writing to String cannot fail");
    push_range(&mut out, range);
    out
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
    }

    /// A 16-byte frame with `point_num` set and no other bytes touched.
    fn empty_frame(point_num: u8) -> [u8; CHSC6X_READ_LEN] {
        let mut f = [0u8; CHSC6X_READ_LEN];
        // Keep it non-degenerate: b[1] is unused by the layout but must not
        // make the frame look like an all-zero bus read.
        f[1] = 0xA5;
        f[CHSC6X_IDX_POINT_NUM] = point_num;
        f
    }

    /// Write one point slot into a frame: 12-bit big-endian pairs with the
    /// flag/id nibbles packed into the high nibbles of the X/Y high bytes.
    fn set_point(frame: &mut [u8; CHSC6X_READ_LEN], slot: usize, flag: u8, id: u8, x: u16, y: u16) {
        let base = point_offset(slot);
        frame[base] = (flag << 4) | ((x >> 8) as u8 & 0x0F);
        frame[base + 1] = (x & 0xFF) as u8;
        frame[base + 2] = (id << 4) | ((y >> 8) as u8 & 0x0F);
        frame[base + 3] = (y & 0xFF) as u8;
    }

    /// Build a one-point frame at `(x, y)` with flag `flag`, id 0.
    fn one_point(x: u16, y: u16) -> [u8; CHSC6X_READ_LEN] {
        let mut frame = empty_frame(1);
        set_point(&mut frame, 0, CHSC6X_FLAG_DOWN, 0, x, y);
        frame
    }

    fn decode(frame: &[u8]) -> Chsc6xReport {
        decode_sample(frame, Chsc6xEncoding::Bits12Be).expect("valid frame must decode")
    }

    fn decoded_sample(frame: &[u8]) -> Chsc6xSample {
        decode(frame).sample()
    }

    // ── frame layout: point count and degenerate frames ──────────────────

    #[test]
    fn point_num_zero_is_a_release_not_an_error() {
        let r = decode(&empty_frame(0));
        assert_eq!(r.point_num, 0);
        assert_eq!(r.sample(), Chsc6xSample::Released);
        assert_eq!(r.active_points().count(), 0);
    }

    #[test]
    fn all_zero_frame_is_a_typed_error() {
        let frame = [0u8; CHSC6X_READ_LEN];
        assert_eq!(
            decode_sample(&frame, Chsc6xEncoding::Bits12Be),
            Err(Chsc6xDecodeError::DegenerateFrame { all_ones: false })
        );
    }

    #[test]
    fn all_ones_frame_is_a_typed_error_not_a_touch_at_4095() {
        // The reason this check exists: `0xFF` bytes decode to
        // (0x0FFF, 0x0FFF) = (4095, 4095) if you naively run the nibble
        // math, which is entirely plausible-looking to a UI.
        let frame = [0xFFu8; CHSC6X_READ_LEN];
        assert_eq!(
            decode_sample(&frame, Chsc6xEncoding::Bits12Be),
            Err(Chsc6xDecodeError::DegenerateFrame { all_ones: true })
        );
        // ... and the naive decode really would have produced that.
        let naive_x = (((frame[3] & 0x0F) as u16) << 8) | frame[4] as u16;
        let naive_y = (((frame[5] & 0x0F) as u16) << 8) | frame[6] as u16;
        assert_eq!((naive_x, naive_y), (4095, 4095));
    }

    #[test]
    fn point_num_is_masked_to_three_bits() {
        let mut frame = empty_frame(0);
        frame[CHSC6X_IDX_POINT_NUM] = 0xF9; // low three bits = 1
        assert_eq!(decode(&frame).point_num, 1);
        frame[CHSC6X_IDX_POINT_NUM] = 0xFA; // low three bits = 2
        assert_eq!(decode(&frame).point_num, 2);
    }

    #[test]
    fn point_num_above_the_two_decodable_slots_keeps_both_points_and_the_count() {
        let mut frame = empty_frame(5);
        set_point(&mut frame, 0, CHSC6X_FLAG_DOWN, 1, 10, 20);
        set_point(&mut frame, 1, CHSC6X_FLAG_DOWN, 2, 30, 40);
        let r = decode(&frame);
        assert_eq!(r.point_num, 5, "the count is kept verbatim as evidence");
        assert_eq!(r.active_points().count(), 2, "only two slots fit the frame");
        assert_eq!(r.points[0].x, 10);
        assert_eq!(r.points[1].x, 30);
    }

    // ── frame layout: coordinates ────────────────────────────────────────

    #[test]
    fn single_point_at_each_native_corner() {
        for (x, y) in [(0u16, 0u16), (239, 0), (0, 319), (239, 319)] {
            assert_eq!(
                decoded_sample(&one_point(x, y)),
                Chsc6xSample::Touched { x, y },
                "raw ({}, {})",
                x,
                y
            );
        }
    }

    #[test]
    fn twelve_bit_width_is_visible_in_the_high_nibble() {
        // y = 319 arrives as high nibble 0x1 + low byte 0x3F, and x = 239 as
        // 0x00 + 0xEF: single-byte reads could not express either the Y axis
        // range or the panel's Y extent at all.
        let frame = one_point(239, 319);
        let base = point_offset(0);
        assert_eq!(frame[base], 0x00, "x high nibble (flag=0)");
        assert_eq!(frame[base + 1], 0xEF, "x low byte");
        assert_eq!(frame[base + 2] & 0x0F, 0x01, "y high nibble");
        assert_eq!(frame[base + 3], 0x3F, "y low byte");

        let p = *decode(&frame).primary_point().expect("must have a point");
        assert_eq!((p.x, p.y), (239, 319));
        assert!(p.y > 255, "the whole point of 12 bits: Y is a 320-px axis");
    }

    #[test]
    fn flags_and_ids_come_from_the_high_nibbles_without_leaking_into_xy() {
        let mut frame = empty_frame(1);
        set_point(&mut frame, 0, CHSC6X_FLAG_CONTACT, 0xA, 0x123, 0x2AB);
        let p = decode(&frame).points[0];
        assert_eq!(p.flag, CHSC6X_FLAG_CONTACT);
        assert_eq!(p.id, 0xA);
        assert_eq!((p.x, p.y), (0x123, 0x2AB));
        assert!(!p.skipped);
    }

    #[test]
    fn a_skip_marked_point_is_decoded_but_not_active() {
        // `(b[base] & 0xC0) == 0xC0` marks the slot as not-a-real-point.
        let mut frame = empty_frame(1);
        set_point(&mut frame, 0, CHSC6X_FLAG_DOWN, 0, 100, 200);
        let base = point_offset(0);
        frame[base] |= CHSC6X_SKIP_MASK;
        let r = decode(&frame);
        assert!(r.points[0].skipped, "the skip marker must be seen");
        assert_eq!(
            (r.points[0].x, r.points[0].y),
            (100, 200),
            "coordinates are still decoded as evidence"
        );
        assert_eq!(r.active_points().count(), 0);
        assert_eq!(r.sample(), Chsc6xSample::Released);
    }

    #[test]
    fn only_the_full_c0_pattern_skips() {
        // Flag values 0x4 (up) and 0x8 (contact) must NOT be mistaken for a
        // skip: the marker needs both bits.
        for flag in [CHSC6X_FLAG_DOWN, CHSC6X_FLAG_UP, CHSC6X_FLAG_CONTACT] {
            let mut frame = empty_frame(1);
            set_point(&mut frame, 0, flag, 0, 10, 20);
            let p = decode(&frame).points[0];
            assert!(!p.skipped, "flag {} must not look skipped", flag);
        }
        // 0xC..0xF do have both bits and are skipped.
        for flag in [0xC, 0xD, 0xE, 0xF] {
            let mut frame = empty_frame(1);
            set_point(&mut frame, 0, flag, 0, 10, 20);
            assert!(decode(&frame).points[0].skipped, "flag {}", flag);
        }
    }

    #[test]
    fn two_points_are_both_decoded_and_point_one_evidence_is_kept() {
        let mut frame = empty_frame(2);
        set_point(&mut frame, 0, CHSC6X_FLAG_DOWN, 3, 10, 20);
        set_point(&mut frame, 1, CHSC6X_FLAG_DOWN, 7, 200, 300);
        let r = decode(&frame);
        assert_eq!(r.point_num, 2);
        assert_eq!(
            r.points[1],
            Chsc6xPoint {
                index: 1,
                flag: CHSC6X_FLAG_DOWN,
                id: 7,
                skipped: false,
                x: 200,
                y: 300,
            }
        );
        assert_eq!(r.active_points().count(), 2);
        assert_eq!(
            r.sample(),
            Chsc6xSample::Touched { x: 10, y: 20 },
            "point 0 is the primary"
        );
    }

    #[test]
    fn point_one_becomes_primary_when_point_zero_lifts() {
        // A two-finger gesture where finger 0 lifted: the still-down finger 1
        // must drive the sample rather than the frame reading as a release.
        let mut frame = empty_frame(2);
        set_point(&mut frame, 0, CHSC6X_FLAG_UP, 0, 10, 20);
        set_point(&mut frame, 1, CHSC6X_FLAG_CONTACT, 1, 200, 300);
        let r = decode(&frame);
        assert!(r.points[0].is_up());
        assert_eq!(
            r.sample(),
            Chsc6xSample::Touched { x: 200, y: 300 },
            "the non-lifting active point is primary"
        );
    }

    #[test]
    fn a_lone_explicit_up_point_reads_as_released() {
        let mut frame = empty_frame(1);
        set_point(&mut frame, 0, CHSC6X_FLAG_UP, 0, 10, 20);
        let r = decode(&frame);
        assert_eq!(r.active_points().count(), 1, "the lift is still evidence");
        assert_eq!(r.sample(), Chsc6xSample::Released);
    }

    #[test]
    fn second_slot_is_inactive_when_only_one_point_is_reported() {
        let mut frame = empty_frame(1);
        set_point(&mut frame, 0, CHSC6X_FLAG_DOWN, 0, 10, 20);
        // Stale leftovers in slot 1, as a real controller can leave behind.
        set_point(&mut frame, 1, CHSC6X_FLAG_DOWN, 0, 239, 319);
        let r = decode(&frame);
        assert!(
            !r.points[1].is_active(r.point_num),
            "slot 1 is outside point_num"
        );
        assert_eq!(r.active_points().count(), 1);
        assert_eq!(r.sample(), Chsc6xSample::Touched { x: 10, y: 20 });
    }

    #[test]
    fn raw_is_all_sixteen_bytes_verbatim() {
        let frame = one_point(0x123, 0x2AB);
        let r = decode(&frame);
        assert_eq!(r.raw_slice(), &frame[..]);
        assert_eq!(r.raw_slice().len(), 16);
        assert_eq!(r.encoding, Chsc6xEncoding::Bits12Be);
        assert_eq!(r.encoding.read_len(), 16);
        assert_eq!(r.encoding.as_str(), "bits12be");
        assert_eq!(Chsc6xEncoding::default(), Chsc6xEncoding::Bits12Be);
        assert_eq!(Chsc6xEncoding::Bits12Be.max_raw(), 0x0FFF);
    }

    // ── frame layout: buffer handling ────────────────────────────────────

    #[test]
    fn empty_buffer_is_a_typed_error() {
        assert_eq!(
            decode_sample(&[], Chsc6xEncoding::Bits12Be),
            Err(Chsc6xDecodeError::ShortBuffer {
                got: 0,
                expected: 16
            })
        );
    }

    #[test]
    fn truncated_buffers_are_typed_errors() {
        for len in 1..CHSC6X_READ_LEN {
            // Non-degenerate content, so the length check is what fires.
            let buf = vec![0x5Au8; len];
            assert_eq!(
                decode_sample(&buf, Chsc6xEncoding::Bits12Be),
                Err(Chsc6xDecodeError::ShortBuffer {
                    got: len,
                    expected: 16
                }),
                "length {}",
                len
            );
        }
    }

    #[test]
    fn over_long_buffers_are_typed_errors_not_truncated_reads() {
        // Includes the 17-byte case: a one-byte register pointer read one
        // byte too far must fail loudly rather than silently decode.
        for len in [17usize, 32, 64] {
            let buf = vec![0x5Au8; len];
            assert_eq!(
                decode_sample(&buf, Chsc6xEncoding::Bits12Be),
                Err(Chsc6xDecodeError::LongBuffer {
                    got: len,
                    expected: 16
                }),
                "length {}",
                len
            );
        }
    }

    #[test]
    fn decode_errors_display_and_implement_error() {
        let short = Chsc6xDecodeError::ShortBuffer {
            got: 3,
            expected: 16,
        };
        let long = Chsc6xDecodeError::LongBuffer {
            got: 20,
            expected: 16,
        };
        let ones = Chsc6xDecodeError::DegenerateFrame { all_ones: true };
        let zeros = Chsc6xDecodeError::DegenerateFrame { all_ones: false };
        assert!(short.to_string().contains("truncated"));
        assert!(long.to_string().contains("over-long"));
        assert!(ones.to_string().contains("0xFF"));
        assert!(zeros.to_string().contains("0x00"));
        let _boxed: Box<dyn std::error::Error> = Box::new(short);
    }

    #[test]
    fn report_display_carries_count_flags_ids_and_every_raw_byte() {
        let mut frame = empty_frame(2);
        set_point(&mut frame, 0, CHSC6X_FLAG_DOWN, 0x2, 120, 200);
        set_point(&mut frame, 1, CHSC6X_FLAG_UP, 0xB, 239, 319);
        let r = decode(&frame);
        let line = r.to_string();
        assert!(line.contains("num=2"), "{}", line);
        assert!(line.contains("int=unobserved"), "{}", line);
        assert!(line.contains("enc=bits12be"), "{}", line);
        assert!(line.contains("sample=touched(120,200)"), "{}", line);
        assert!(line.contains("p0={flag=0 id=2 xy=(120,200)}"), "{}", line);
        assert!(
            line.contains("p1={flag=4 id=11 xy=(239,319) up}"),
            "{}",
            line
        );
        for byte in frame {
            assert!(
                line.contains(&format!("{:02X}", byte)),
                "byte {:02X} must appear in {}",
                byte,
                line
            );
        }

        // Skipped + inactive markers.
        let mut skip = empty_frame(1);
        set_point(&mut skip, 1, 0xF, 0, 1, 2);
        let line = decode(&skip).to_string();
        assert!(
            line.contains("p1={flag=15 id=0 xy=(1,2) skip inactive}"),
            "{}",
            line
        );

        // Released sample rendering.
        assert!(decode(&empty_frame(0))
            .to_string()
            .contains("sample=released"));
    }

    #[test]
    fn int_observation_is_optional_and_cannot_change_a_decode() {
        let frame = one_point(11, 22);
        let base = decode(&frame);
        for int_asserted in [None, Some(true), Some(false)] {
            let r = base.with_int_asserted(int_asserted);
            assert_eq!(r.int_asserted, int_asserted);
            // Everything the driver acts on is untouched.
            assert_eq!(r.sample(), base.sample());
            assert_eq!(r.point_num, base.point_num);
            assert_eq!(r.points, base.points);
            assert_eq!(r.raw, base.raw);
        }
        assert!(base
            .with_int_asserted(Some(true))
            .to_string()
            .contains("int=asserted"));
    }

    // ── fuzz / property ─────────────────────────────────────────────────

    #[test]
    fn random_buffers_never_panic_and_decode_only_at_the_exact_length() {
        let mut rng = Lcg(0x5EED_6C35_0000_0001);
        for round in 0..2_000 {
            let len = (rng.next_u32() as usize) % 21;
            let mut buf = [0u8; 20];
            for byte in buf.iter_mut() {
                *byte = rng.next_u8();
            }
            let slice = &buf[..len];
            match decode_sample(slice, Chsc6xEncoding::Bits12Be) {
                Ok(report) => {
                    assert_eq!(
                        slice.len(),
                        16,
                        "round {}: only a 16-byte frame may decode",
                        round
                    );
                    assert_eq!(report.raw_slice(), slice);
                    assert!(report.point_num <= CHSC6X_POINT_NUM_MASK);
                    for p in &report.points {
                        assert!(p.x <= 0x0FFF, "x={} exceeds 12 bits", p.x);
                        assert!(p.y <= 0x0FFF, "y={} exceeds 12 bits", p.y);
                    }
                }
                Err(e) => {
                    if slice.len() != 16 {
                        assert!(
                            matches!(
                                e,
                                Chsc6xDecodeError::ShortBuffer { .. }
                                    | Chsc6xDecodeError::LongBuffer { .. }
                            ),
                            "round {}: wrong-length buffer gave {:?}",
                            round,
                            e
                        );
                    } else {
                        assert_eq!(
                            e,
                            Chsc6xDecodeError::DegenerateFrame {
                                all_ones: slice.iter().all(|&b| b == 0xFF)
                            },
                            "round {}: a 16-byte non-degenerate frame must decode",
                            round
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn random_points_stay_inside_the_screen_rect_for_every_rotation() {
        let mut rng = Lcg(0xC0FF_EE00_1234_5678);
        for rotation in [
            Chsc6xRotation::Deg0,
            Chsc6xRotation::Deg90,
            Chsc6xRotation::Deg180,
            Chsc6xRotation::Deg270,
        ] {
            let t = Chsc6xTransform::new(rotation, CHSC6X_NATIVE_EXTENT);
            let (sw, sh) = t.screen_extent();
            for _ in 0..1_500 {
                let raw = (rng.next_u32() as u16, rng.next_u32() as u16);
                let (x, y) = t.to_screen(raw);
                assert!(
                    (0..sw as i32).contains(&x) && (0..sh as i32).contains(&y),
                    "{:?}: raw {:?} gave ({}, {}) outside {}x{}",
                    rotation,
                    raw,
                    x,
                    y,
                    sw,
                    sh
                );
                let back = t.from_screen((x, y));
                assert!(back.0 < CHSC6X_NATIVE_EXTENT.0);
                assert!(back.1 < CHSC6X_NATIVE_EXTENT.1);
            }
        }
    }

    #[test]
    fn random_screen_points_clamp_without_panicking() {
        let mut rng = Lcg(0x1234_ABCD_0000_9876);
        for rotation in [
            Chsc6xRotation::Deg0,
            Chsc6xRotation::Deg90,
            Chsc6xRotation::Deg180,
            Chsc6xRotation::Deg270,
        ] {
            let t = Chsc6xTransform::new(rotation, CHSC6X_NATIVE_EXTENT);
            for _ in 0..500 {
                let _ = t.from_screen((rng.next_u32() as i32, rng.next_u32() as i32));
                let _ = t.from_screen((-(rng.next_u32() as i32), -(rng.next_u32() as i32)));
                let _ = t.from_screen((i32::MIN, i32::MAX));
            }
        }
    }

    // ── transform: the four rotation cases ──────────────────────────────

    #[test]
    fn boot_log_line_names_the_native_and_screen_extents() {
        // The exact text a bring-up reads. `screen` is the extent the
        // transform produces, never a point and never a truncated `native`:
        // in portrait it repeats (240, 320); in landscape it swaps.
        for (rotation, line) in [
            (
                Chsc6xRotation::Deg0,
                "chsc6x transform: rotation=Deg0 native=(240, 320) screen=(240, 320)",
            ),
            (
                Chsc6xRotation::Deg90,
                "chsc6x transform: rotation=Deg90 native=(240, 320) screen=(320, 240)",
            ),
            (
                Chsc6xRotation::Deg180,
                "chsc6x transform: rotation=Deg180 native=(240, 320) screen=(240, 320)",
            ),
            (
                Chsc6xRotation::Deg270,
                "chsc6x transform: rotation=Deg270 native=(240, 320) screen=(320, 240)",
            ),
        ] {
            assert_eq!(
                Chsc6xTransform::new(rotation, CHSC6X_NATIVE_EXTENT).log_line(),
                line,
            );
        }
    }

    #[test]
    fn boot_log_line_screen_field_tracks_a_non_default_native_extent() {
        // Not hard-coded to the shipped panel: a differently-sized controller
        // states its own native extent and the logged `screen` follows.
        let t = Chsc6xTransform::new(Chsc6xRotation::Deg90, (123, 456));
        assert_eq!(
            t.log_line(),
            "chsc6x transform: rotation=Deg90 native=(123, 456) screen=(456, 123)",
        );
    }

    #[test]
    fn deg0_is_the_identity_in_portrait() {
        let t = Chsc6xTransform::new(Chsc6xRotation::Deg0, CHSC6X_NATIVE_EXTENT);
        assert_eq!(t.screen_extent(), (240, 320));
        for (raw, expected) in [
            ((0u16, 0u16), (0, 0)),
            ((239, 0), (239, 0)),
            ((0, 319), (0, 319)),
            ((239, 319), (239, 319)),
            ((120, 160), (120, 160)),
        ] {
            assert_eq!(t.to_screen(raw), expected, "raw {:?}", raw);
        }
    }

    #[test]
    fn deg90_corners() {
        // lx = (H-1) - py, ly = px
        let t = Chsc6xTransform::new(Chsc6xRotation::Deg90, CHSC6X_NATIVE_EXTENT);
        assert_eq!(t.screen_extent(), UI_SCREEN_EXTENT);
        for (raw, expected) in [
            ((0u16, 0u16), (319, 0)),
            ((239, 0), (319, 239)),
            ((0, 319), (0, 0)),
            ((239, 319), (0, 239)),
            ((120, 160), (159, 120)),
        ] {
            assert_eq!(t.to_screen(raw), expected, "raw {:?}", raw);
        }
    }

    #[test]
    fn deg180_corners() {
        // lx = (W-1) - px, ly = (H-1) - py
        let t = Chsc6xTransform::new(Chsc6xRotation::Deg180, CHSC6X_NATIVE_EXTENT);
        assert_eq!(t.screen_extent(), (240, 320), "portrait output");
        for (raw, expected) in [
            ((0u16, 0u16), (239, 319)),
            ((239, 0), (0, 319)),
            ((0, 319), (239, 0)),
            ((239, 319), (0, 0)),
            ((120, 160), (119, 159)),
        ] {
            assert_eq!(t.to_screen(raw), expected, "raw {:?}", raw);
        }
    }

    #[test]
    fn deg270_corners() {
        // lx = py, ly = (W-1) - px
        let t = Chsc6xTransform::new(Chsc6xRotation::Deg270, CHSC6X_NATIVE_EXTENT);
        assert_eq!(t.screen_extent(), UI_SCREEN_EXTENT);
        for (raw, expected) in [
            ((0u16, 0u16), (0, 239)),
            ((239, 0), (0, 0)),
            ((0, 319), (319, 239)),
            ((239, 319), (319, 0)),
            ((120, 160), (160, 119)),
        ] {
            assert_eq!(t.to_screen(raw), expected, "raw {:?}", raw);
        }
    }

    #[test]
    fn each_rotation_round_trips_all_four_screen_corners() {
        for rotation in [
            Chsc6xRotation::Deg0,
            Chsc6xRotation::Deg90,
            Chsc6xRotation::Deg180,
            Chsc6xRotation::Deg270,
        ] {
            let t = Chsc6xTransform::new(rotation, CHSC6X_NATIVE_EXTENT);
            let (sw, sh) = t.screen_extent();
            let corners = [
                (0i32, 0i32),
                (sw as i32 - 1, 0),
                (0, sh as i32 - 1),
                (sw as i32 - 1, sh as i32 - 1),
                (sw as i32 / 2, sh as i32 / 2),
            ];
            for screen in corners {
                let raw = t.from_screen(screen);
                assert_eq!(
                    t.to_screen(raw),
                    screen,
                    "{:?}: screen {:?} -> raw {:?} must map back",
                    rotation,
                    screen,
                    raw
                );
            }
            // ... and from the raw side, for the native corners.
            for raw in [(0u16, 0u16), (239, 0), (0, 319), (239, 319), (120, 160)] {
                let screen = t.to_screen(raw);
                assert_eq!(
                    t.from_screen(screen),
                    raw,
                    "{:?}: raw {:?} -> screen {:?} must map back",
                    rotation,
                    raw,
                    screen
                );
            }
        }
    }

    #[test]
    fn out_of_range_raw_clamps_to_the_nearest_edge() {
        // A 12-bit sample can carry x/y up to 4095 even though the panel's
        // native extent is 240x320; each rotation must pin it to an edge of
        // ITS OWN output rect rather than escaping it.
        let cases = [
            (Chsc6xRotation::Deg0, (239, 319)),
            (Chsc6xRotation::Deg90, (0, 239)),
            (Chsc6xRotation::Deg180, (0, 0)),
            (Chsc6xRotation::Deg270, (319, 0)),
        ];
        for (rotation, expected) in cases {
            let t = Chsc6xTransform::new(rotation, CHSC6X_NATIVE_EXTENT);
            assert_eq!(
                t.to_screen((4095, 4095)),
                expected,
                "{:?}: (4095, 4095) must pin to the nearest edge",
                rotation
            );
            // Nothing can escape the screen rect, whatever the input.
            let (sw, sh) = t.screen_extent();
            for raw in [(4095u16, 0u16), (0, 4095), (u16::MAX, u16::MAX), (240, 320)] {
                let (x, y) = t.to_screen(raw);
                assert!(
                    (0..sw as i32).contains(&x) && (0..sh as i32).contains(&y),
                    "{:?}: raw {:?} escaped the {}x{} screen rect",
                    rotation,
                    raw,
                    sw,
                    sh
                );
            }
        }
    }

    #[test]
    fn meshtastic_mapping_is_not_any_of_the_four_cases() {
        // The caveat in `CHSC6X_UI_ROTATION`'s doc: Meshtastic's working
        // mapping for this panel is (319 - py, 239 - px), which is the
        // composition of ITS MADCTL baseline with its rotation — not the
        // same function as any single case here, so it cannot be used to
        // derive the selection. Two rotations necessarily agree at some
        // points (the corners of the raw and UI rects overlap), so compare
        // over a probe set and require a real disagreement from each case.
        let meshtastic = |raw: (u16, u16)| (319 - raw.1 as i32, 239 - raw.0 as i32);
        let probes = [(0u16, 0u16), (239, 0), (0, 319), (239, 319), (33, 77)];
        for rotation in [
            Chsc6xRotation::Deg0,
            Chsc6xRotation::Deg90,
            Chsc6xRotation::Deg180,
            Chsc6xRotation::Deg270,
        ] {
            let ours = Chsc6xTransform::new(rotation, CHSC6X_NATIVE_EXTENT);
            assert!(
                probes
                    .iter()
                    .any(|&raw| ours.to_screen(raw) != meshtastic(raw)),
                "{:?} must not be the same mapping as Meshtastic's",
                rotation
            );
        }
        // Concrete disagreement for the selected case, for the record.
        let t = Chsc6xTransform::default();
        assert_ne!(t.to_screen((0, 0)), meshtastic((0, 0)));
        assert_ne!(t.to_screen((120, 160)), meshtastic((120, 160)));
    }

    #[test]
    fn deg90_display_selects_the_deg270_formula() {
        // The firmware drives the UI's display at `mipidsi::Rotation::Deg90`
        // (firmware/src/ui/display.rs), which — given the controller's 180°
        // baseline — selects the Deg270 formula. That formula is exactly the
        // GT911 transform this repo already ships for the same display
        // rotation (`firmware/src/ui/platform.rs::dispatch_touch`):
        //   lx = raw_y; ly = (240 - 1) - raw_x
        assert_eq!(CHSC6X_UI_ROTATION, Chsc6xRotation::Deg270);
        let t = Chsc6xTransform::default();
        for (raw_x, raw_y) in [(0u16, 0u16), (239, 0), (0, 319), (239, 319), (17, 250)] {
            let platform = (raw_y as i32, (239i32).saturating_sub(raw_x as i32));
            assert_eq!(
                t.to_screen((raw_x, raw_y)),
                platform,
                "raw ({}, {}) must match platform.rs's verified Deg90 math",
                raw_x,
                raw_y
            );
        }
    }

    #[test]
    fn orientation_selects_the_measured_landscape_and_portrait_formulas() {
        // These are MEASURED selections, not derived ones. The four-corner
        // tap test was run in both frames on the same Heltec V4 R2 TFT kit:
        //   - landscape was correct under `Deg270`, the formula this driver
        //     has always shipped, so landscape must stay `Deg270`;
        //   - portrait under the guessed `Deg180` sent every tap to the
        //     diagonally opposite target (a 180° error), so portrait is the
        //     identity `Deg0`.
        // A "simplification" that makes one frame's mapping follow the other,
        // or re-derives either from the display rotation, contradicts the
        // tap test and has to say why.
        assert_eq!(
            ui_rotation_for(Orientation::Landscape),
            Chsc6xRotation::Deg270
        );
        assert_eq!(ui_rotation_for(Orientation::Portrait), Chsc6xRotation::Deg0);
        assert_eq!(CHSC6X_LANDSCAPE_UI_ROTATION, Chsc6xRotation::Deg270);
        assert_eq!(CHSC6X_PORTRAIT_UI_ROTATION, Chsc6xRotation::Deg0);
        assert_eq!(
            CHSC6X_UI_ROTATION,
            Chsc6xRotation::Deg270,
            "the backwards-compatible name must stay the verified landscape value"
        );

        // The portrait tap test, as executable assertions: the logical frame
        // is 240x320, and identity means the raw corner a tap reports IS the
        // logical corner the user touched. `Deg180` — the value the tap test
        // rejected — maps those same four raw corners to the diagonally
        // opposite ones, which is exactly the 180° error that was observed.
        let portrait = Chsc6xTransform::for_orientation(Orientation::Portrait);
        assert_eq!(portrait.screen_extent(), CHSC6X_NATIVE_EXTENT);
        for corner in [(0u16, 0u16), (239, 0), (0, 319), (239, 319)] {
            let logical = (corner.0 as i32, corner.1 as i32);
            assert_eq!(
                portrait.to_screen(corner),
                logical,
                "portrait: a tap on logical corner {:?} must arrive there",
                logical
            );
        }
        let rejected = Chsc6xTransform::new(Chsc6xRotation::Deg180, CHSC6X_NATIVE_EXTENT);
        assert_eq!(
            rejected.to_screen((0, 0)),
            (239, 319),
            "`Deg180` is the half-turn the portrait tap test rejected"
        );

        let landscape = Chsc6xTransform::for_orientation(Orientation::Landscape);
        assert_eq!(landscape.screen_extent(), UI_SCREEN_EXTENT);
        assert_eq!(landscape, Chsc6xTransform::default());
    }

    #[test]
    fn default_transform_uses_the_verified_constant_and_native_extent() {
        let t = Chsc6xTransform::default();
        assert_eq!(t.rotation, CHSC6X_UI_ROTATION);
        assert_eq!(t.native, CHSC6X_NATIVE_EXTENT);
        assert_eq!(t.screen_extent(), UI_SCREEN_EXTENT);
        assert_eq!(CHSC6X_NATIVE_EXTENT, (240, 320));
        assert_eq!(UI_SCREEN_EXTENT, (320, 240));
        // The free function is the same mapping.
        for raw in [(0u16, 0u16), (1, 2), (120, 160), (239, 319), (300, 400)] {
            assert_eq!(
                to_screen(raw, CHSC6X_NATIVE_EXTENT, CHSC6X_UI_ROTATION),
                t.to_screen(raw),
                "raw {:?}",
                raw
            );
        }
    }

    #[test]
    fn degenerate_native_extent_never_panics() {
        // A zero/garbage native extent must clamp to the origin, not
        // underflow.
        for rotation in [
            Chsc6xRotation::Deg0,
            Chsc6xRotation::Deg90,
            Chsc6xRotation::Deg180,
            Chsc6xRotation::Deg270,
        ] {
            for native in [(0u16, 0u16), (0, 320), (240, 0), (1, 1)] {
                let t = Chsc6xTransform::new(rotation, native);
                let _ = t.to_screen((0, 0));
                let _ = t.to_screen((u16::MAX, u16::MAX));
                let _ = t.from_screen((0, 0));
                let _ = t.from_screen((i32::MAX, i32::MIN));
            }
        }
    }

    // ── dispatch-stage policy: the transform runs exactly once ──────────

    #[test]
    fn gt911_and_chsc6x_native_extents_agree_today() {
        // Two independent constants on purpose (see `GT911_NATIVE_EXTENT`);
        // they agree today, and that agreement is a fact worth asserting so a
        // re-measurement of one panel is a visible test change, not a silent
        // cross-panel assumption.
        assert_eq!(GT911_NATIVE_EXTENT, CHSC6X_NATIVE_EXTENT);
    }

    #[test]
    fn platform_stage_matches_the_documented_t_deck_corners() {
        // The 4-corner expectations from `dispatch_touch`'s doc comment,
        // verbatim: landscape corner ← GT911 raw native portrait point.
        let stage = TouchTransformStage::Platform;
        for (raw, logical, corner) in [
            ((239u16, 0u16), (0i32, 0i32), "landscape top-left"),
            ((239, 319), (319, 0), "landscape top-right"),
            ((0, 0), (0, 239), "landscape bottom-left"),
            ((0, 319), (319, 239), "landscape bottom-right"),
        ] {
            assert_eq!(
                stage.to_logical(raw, UI_SCREEN_EXTENT),
                logical,
                "{} ← raw {:?}",
                corner,
                raw
            );
        }
    }

    #[test]
    fn platform_stage_is_byte_identical_to_the_pre_extraction_dispatch_expression() {
        // The exact two lines `firmware/src/ui/platform.rs::dispatch_touch`
        // computed before the mapping moved here. Anything other than `==`
        // means the T-Deck's hardware-verified tap mapping changed.
        const GT911_NATIVE_WIDTH: u16 = 240; // the const that old code declared
        let legacy = |raw: (u16, u16)| {
            let lx = raw.1 as i32;
            let ly = (GT911_NATIVE_WIDTH - 1).saturating_sub(raw.0) as i32;
            (lx, ly)
        };
        let stage = TouchTransformStage::Platform;
        for raw in [
            (0u16, 0u16),
            (239, 0),
            (0, 319),
            (239, 319),
            (1, 2),
            (238, 318),
            (120, 160),
            // Out-of-frame raw values: the legacy code did NOT clamp `lx`,
            // and this arm must not start doing so.
            (240, 0),
            (0, 320),
            (4000, 4000),
            (u16::MAX, u16::MAX),
        ] {
            assert_eq!(
                stage.to_logical(raw, UI_SCREEN_EXTENT),
                legacy(raw),
                "raw {:?}",
                raw
            );
        }

        // Exhaustive over the whole native portrait grid: every point the
        // GT911 can actually report maps exactly as the pre-extraction code
        // did, not just the sampled ones above.
        for x in 0..GT911_NATIVE_EXTENT.0 {
            for y in 0..GT911_NATIVE_EXTENT.1 {
                assert_eq!(
                    stage.to_logical((x, y), UI_SCREEN_EXTENT),
                    legacy((x, y)),
                    "raw ({}, {})",
                    x,
                    y
                );
            }
        }
    }

    #[test]
    fn platform_stage_agrees_with_the_deg270_chsc6x_formula_inside_the_frame() {
        // Both shipped panels are native portrait 240×320 under a 320×240
        // logical frame, and the T-Deck's mapping is the Deg270 formula —
        // which is why `CHSC6X_UI_ROTATION` was chosen to match it
        // (`deg90_display_selects_the_deg270_formula`). They differ ONLY
        // outside the frame: `to_screen` clamps, the platform arm keeps the
        // legacy pass-through (pinned by the test above).
        let t = Chsc6xTransform::default();
        for raw in [
            (0u16, 0u16),
            (239, 0),
            (0, 319),
            (239, 319),
            (17, 250),
            (120, 160),
        ] {
            assert_eq!(
                TouchTransformStage::Platform.to_logical(raw, UI_SCREEN_EXTENT),
                t.to_screen(raw),
                "raw {:?}",
                raw
            );
        }
    }

    #[test]
    fn driver_stage_is_the_identity_for_points_already_in_screen_space() {
        let stage = TouchTransformStage::Driver;
        for point in [
            (0u16, 0u16),
            (319, 239),
            (0, 239),
            (319, 0),
            (120, 160),
            (160, 119),
        ] {
            assert_eq!(
                stage.to_logical(point, UI_SCREEN_EXTENT),
                (point.0 as i32, point.1 as i32),
                "point {:?} must pass through unchanged",
                point
            );
        }
    }

    #[test]
    fn driver_stage_clamps_out_of_range_points_instead_of_wrapping() {
        let stage = TouchTransformStage::Driver;
        for (point, expected) in [
            ((0u16, 0u16), (0, 0)),
            ((319, 239), (319, 239)),
            ((320, 0), (319, 0)),
            ((0, 240), (0, 239)),
            ((320, 240), (319, 239)),
            ((4095, 4095), (319, 239)),
            ((u16::MAX, u16::MAX), (319, 239)),
        ] {
            assert_eq!(
                stage.to_logical(point, UI_SCREEN_EXTENT),
                expected,
                "point {:?}",
                point
            );
        }
        // A wrap would land on the opposite edge and look like a real tap
        // there — the failure mode clamping exists to prevent.
        for point in [(320u16, 0u16), (0, 240), (u16::MAX, u16::MAX)] {
            assert_ne!(
                stage.to_logical(point, UI_SCREEN_EXTENT),
                (0, 0),
                "point {:?} must clamp, not wrap",
                point
            );
        }
    }

    #[test]
    fn heltec_path_is_identity_not_the_composed_double_transform() {
        // THE REGRESSION TEST for the double transform. On the Heltec the
        // `TouchEvent` point is already `Chsc6xTransform` output, so the
        // dispatch stage must pass it through. Running the platform stage on
        // top of it — what the bug did — composes the two mappings into
        // `(239 − px, 239 − py)`, a net rotation of the frame (and an X-range
        // collapse to 0..=239 on a 320-px surface).
        let driver = Chsc6xTransform::default(); // = CHSC6X_UI_ROTATION (Deg270)
        let stage = TouchTransformStage::Driver;
        for raw in [
            (0u16, 0u16),
            (239, 0),
            (0, 319),
            (239, 319),
            (120, 160),
            (37, 254),
        ] {
            let transformed = driver.to_screen(raw);
            let point = (transformed.0 as u16, transformed.1 as u16);

            let dispatched = stage.to_logical(point, UI_SCREEN_EXTENT);
            assert_eq!(
                dispatched, transformed,
                "raw {:?}: the driver's logical {:?} must reach Slint unchanged",
                raw, transformed
            );

            let doubled = TouchTransformStage::Platform.to_logical(point, UI_SCREEN_EXTENT);
            assert_ne!(
                doubled, dispatched,
                "raw {:?}: the composed double transform must never be the Heltec path",
                raw
            );

            // ... and the composition really is the documented net rotation,
            // so a future re-introduction of a second transform fails here
            // with the bug's own signature rather than a bare inequality.
            assert_eq!(
                doubled,
                (
                    GT911_NATIVE_EXTENT
                        .0
                        .saturating_sub(1)
                        .saturating_sub(raw.0) as i32,
                    GT911_NATIVE_EXTENT
                        .0
                        .saturating_sub(1)
                        .saturating_sub(raw.1) as i32,
                ),
                "raw {:?}: double transform must be (239 − px, 239 − py)",
                raw
            );
        }
    }

    #[test]
    fn the_board_selects_the_stage_and_never_both() {
        use crate::board::{BoardId, BoardVariant, MemoryVariant, PanelVariant};

        // Every reachable board variant answers, and the answer follows the
        // board id: a board states ONE stage, there is no "both" value.
        for &variant in crate::board::ALL_BOARD_VARIANTS {
            let stage = variant.touch_transform_stage();
            match variant.board_id() {
                BoardId::TDeckPlus => assert_eq!(stage, TouchTransformStage::Platform),
                BoardId::HeltecV4 => assert_eq!(stage, TouchTransformStage::Driver),
            }
        }

        // The T-Deck's answer is the GT911 transform its dispatch stage has
        // always applied; the measured Heltec R2 TFT kit's is the CHSC6x
        // driver's already-applied transform.
        assert_eq!(
            BoardVariant::TDeckPlus.touch_transform_stage(),
            TouchTransformStage::Platform
        );
        assert_eq!(
            BoardVariant::HeltecV4 {
                memory: MemoryVariant::R2,
                panel: PanelVariant::TftKit,
            }
            .touch_transform_stage(),
            TouchTransformStage::Driver
        );
    }

    #[test]
    fn each_stage_is_a_total_function_on_its_whole_input_domain() {
        // Neither stage may panic on any input — including a degenerate
        // logical extent — whichever one a board selects. (The platform
        // arm's pass-through of an out-of-frame `lx` is pinned separately, on
        // purpose; it is not a clamp.)
        for stage in [TouchTransformStage::Driver, TouchTransformStage::Platform] {
            for logical in [UI_SCREEN_EXTENT, (1, 1), (0, 0)] {
                for point in [(0u16, 0u16), (239, 319), (319, 239), (u16::MAX, u16::MAX)] {
                    let _ = stage.to_logical(point, logical);
                }
            }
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
        // A real press afterwards still works, i.e. the bounce left no state
        // behind.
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
    fn silence_infers_the_release_the_frame_never_delivered() {
        let mut d = Chsc6xDebouncer::new();
        assert_eq!(d.update(0, at(7, 8)), None);
        assert_eq!(
            d.update(20, at(7, 8)),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (7, 8)
            })
        );
        // No further frame at all: only the silence timer can end the
        // gesture. 39ms after the last contact is still inside the window...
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
    fn a_real_frame_sequence_drives_press_move_release_end_to_end() {
        // Deliverable integration: decode → sample → debouncer, using real
        // 16-byte frames rather than hand-built samples.
        let mut d = Chsc6xDebouncer::new();
        let press = one_point(120, 200);
        assert_eq!(d.update(0, decode(&press).sample()), None);
        assert_eq!(
            d.update(20, decode(&press).sample()),
            Some(Chsc6xEvent {
                kind: TouchKind::Pressed,
                raw: (120, 200)
            })
        );
        let moved = one_point(130, 210);
        assert_eq!(
            d.update(40, decode(&moved).sample()),
            Some(Chsc6xEvent {
                kind: TouchKind::Moved,
                raw: (130, 210)
            })
        );
        // point_num == 0 is the controller's own release frame.
        assert_eq!(
            d.update(60, decode(&empty_frame(0)).sample()),
            Some(Chsc6xEvent {
                kind: TouchKind::Released,
                raw: (130, 210)
            })
        );
        assert!(!d.is_contact_down());
    }

    #[test]
    fn degenerate_frame_is_not_a_press() {
        // Whatever the caller does with the error, the frame never becomes a
        // touch: the driver contract is "error -> feed Released".
        let mut d = Chsc6xDebouncer::new();
        let sample = match decode_sample(&[0xFFu8; CHSC6X_READ_LEN], Chsc6xEncoding::Bits12Be) {
            Ok(report) => report.sample(),
            Err(_) => Chsc6xSample::Released,
        };
        assert_eq!(sample, Chsc6xSample::Released);
        assert_eq!(d.update(0, sample), None);
        assert!(!d.is_contact_down());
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

#[cfg(all(test, feature = "diagnostics"))]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn all_candidates_covers_every_case_for_a_known_raw_point() {
        // The point is deliberately not a corner shared by every case: only
        // the correct rotation can make it land where the owner tapped.
        let candidates = all_candidates(CHSC6X_NATIVE_EXTENT, (120, 160));
        assert_eq!(
            candidates,
            [
                (Chsc6xRotation::Deg0, (120, 160)),
                (Chsc6xRotation::Deg90, (159, 120)),
                (Chsc6xRotation::Deg180, (119, 159)),
                (Chsc6xRotation::Deg270, (160, 119)),
            ]
        );
        assert_eq!(
            candidates.map(|(rotation, _)| rotation),
            Chsc6xRotation::ALL,
            "candidate order must match the printed order"
        );

        // A native corner, so the owner's first tap pins the case even if
        // they only try one.
        let corners = all_candidates(CHSC6X_NATIVE_EXTENT, (0, 0));
        assert_eq!(
            corners,
            [
                (Chsc6xRotation::Deg0, (0, 0)),
                (Chsc6xRotation::Deg90, (319, 0)),
                (Chsc6xRotation::Deg180, (239, 319)),
                (Chsc6xRotation::Deg270, (0, 239)),
            ]
        );
    }

    #[test]
    fn range_accumulates_monotonic_min_max_and_resets() {
        let mut range = Chsc6xRawRange::new();
        assert!(range.is_empty());
        assert_eq!(
            range,
            Chsc6xRawRange {
                min_x: u16::MAX,
                max_x: 0,
                min_y: u16::MAX,
                max_y: 0,
                events: 0,
            }
        );

        range.update((120, 200));
        assert_eq!(
            (
                range.min_x,
                range.max_x,
                range.min_y,
                range.max_y,
                range.events
            ),
            (120, 120, 200, 200, 1),
            "the first point seeds both ends"
        );

        let observations = [(0u16, 319u16), (239, 0), (120, 160), (17, 250)];
        let mut previous = range;
        for raw in observations {
            range.update(raw);
            assert!(range.min_x <= previous.min_x, "min_x must never rise");
            assert!(range.max_x >= previous.max_x, "max_x must never fall");
            assert!(range.min_y <= previous.min_y, "min_y must never rise");
            assert!(range.max_y >= previous.max_y, "max_y must never fall");
            previous = range;
        }
        assert_eq!(
            (range.min_x, range.max_x, range.min_y, range.max_y),
            (0, 239, 0, 319)
        );
        assert_eq!(range.events, 5);

        range.reset();
        assert!(range.is_empty(), "reset drops the accumulated range");
        range.update((42, 43));
        assert_eq!(
            (
                range.min_x,
                range.max_x,
                range.min_y,
                range.max_y,
                range.events
            ),
            (42, 42, 43, 43, 1),
            "the first point after a reset seeds both ends again"
        );
    }

    #[test]
    fn event_line_has_the_exact_shape_and_never_embeds_a_newline() {
        let transform = Chsc6xTransform::default();
        let mut range = Chsc6xRawRange::new();
        range.update((0, 0));

        let line = format_touch_event(TouchKind::Pressed, (0, 0), transform, &range);
        assert_eq!(
            line,
            "touch: raw=(0,0) kind=pressed case=Deg270 screen=(0,239) \
             candidates=Deg0:(0,0) Deg90:(319,0) Deg180:(239,319) Deg270:(0,239) \
             range=raw_x=0..0 raw_y=0..0 n=1"
        );
        assert!(line.starts_with(TOUCH_LOG_PREFIX));
        assert!(!line.contains('\n') && !line.contains('\r'));
        assert_eq!(line.lines().count(), 1);

        for kind in [TouchKind::Pressed, TouchKind::Moved, TouchKind::Released] {
            let line = format_touch_event(kind, (239, 319), transform, &range);
            assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
            assert!(
                line.contains(
                    "candidates=Deg0:(239,319) Deg90:(0,239) Deg180:(0,0) Deg270:(319,0)"
                ),
                "{line}"
            );
        }
    }

    #[test]
    fn empty_and_populated_range_and_summary_formatting() {
        let transform = Chsc6xTransform::default();
        let mut range = Chsc6xRawRange::new();
        let empty = format_touch_event(TouchKind::Released, (1, 2), transform, &range);
        assert!(
            empty.ends_with("range=raw_x=none raw_y=none n=0"),
            "{empty}"
        );

        range.update((0, 0));
        range.update((239, 319));
        range.update((120, 160));
        let summary = format_calibration_summary(transform, &range);
        assert_eq!(
            summary,
            "touch: calibration summary case=Deg270 range=raw_x=0..239 raw_y=0..319 n=3"
        );
        assert!(summary.starts_with(TOUCH_LOG_PREFIX));
        assert!(!summary.contains('\n') && !summary.contains('\r'));

        range.reset();
        assert_eq!(
            format_calibration_summary(transform, &range),
            "touch: calibration summary case=Deg270 range=raw_x=none raw_y=none n=0"
        );
    }

    #[test]
    fn long_press_summary_is_due_at_the_threshold_and_not_before() {
        assert!(!long_press_summary_due(
            1_000,
            2_499,
            CHSC6X_LONG_PRESS_SUMMARY_MS
        ));
        assert!(long_press_summary_due(
            1_000,
            2_500,
            CHSC6X_LONG_PRESS_SUMMARY_MS
        ));
        assert!(
            !long_press_summary_due(1_000, 500, CHSC6X_LONG_PRESS_SUMMARY_MS),
            "a backwards clock must not trigger the summary"
        );
        assert_eq!(CHSC6X_LONG_PRESS_SUMMARY_MS, 1_500);
    }
}
