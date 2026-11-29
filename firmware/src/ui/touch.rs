// SPDX-License-Identifier: GPL-3.0-only
//! GT911 capacitive touch controller driver for T-Deck Plus.
//!
//! # Hardware
//!
//! The GT911 is a 5-point capacitive touch IC connected via I2C1. The wiring is
//! a board fact and lives in `firmware_core::board`'s T-Deck Plus claim table;
//! `crate::board_pins` binds it. This module receives only the constructed bus
//! driver, never a pin number (ADR-0016 D3 slice (c)):
//! - SDA = `Role::TouchSda`
//! - SCL = `Role::TouchScl`
//! - INT = `Role::TouchInt` (open-drain output from GT911; polled via I2C status
//!   register, not ISR-driven). On this board the table records the same pin as
//!   both `Role::LcdRst` and `Role::TouchInt` — a *known conflict*: LCD reset
//!   owns it, so the GT911 INT line is not usable here.
//! - No RST pin is wired to the GT911 on the T-Deck Plus.
//!
//! # Address-select
//!
//! The GT911 latches its I2C address from the INT pin level during the power-on
//! reset pulse:
//! - INT LOW  at power-on → `0x5D`
//! - INT HIGH at power-on → `0x14`
//!
//! On the T-Deck Plus no firmware-controlled RST pin is connected, so no
//! software-driven address-select pulse is possible.  The board hardware holds INT
//! low at power-on, giving address `0x5D`.  `TouchDriver::new` probes `0x5D` first,
//! then `0x14`, and returns `Err` if neither ACKs — avoiding NAK-forever polling on
//! absent or misconfigured hardware.
//!
//! # Register map (relevant subset)
//!
//! | Address | R/W | Description |
//! |---------|-----|-------------|
//! | 0x8040  | W   | Configuration registers (69 bytes; only touched at init) |
//! | 0x814E  | R/W | Touch status: bit7 = buffer_ready, bits[3:0] = touch count |
//! | 0x814F  | R   | First touch-point track ID (1 byte; NOT included in the REG_POINT0 read window) |
//! | 0x8150  | R   | First touch-point data: x_lo(1), x_hi(1), y_lo(1), y_hi(1), size_lo(1), size_hi(1) — 6 bytes; read as `REG_POINT0` |
//!
//! Writing 0x00 to 0x814E clears the buffer-ready flag.
//!
//! # Usage
//!
//! ```rust,ignore
//! // `i2c` is the shared bus handle (Rc<RefCell<I2cDriver>>); the keyboard
//! // co-processor shares the same bus — clone it for each driver.
//! let mut touch = TouchDriver::new(i2c.clone())?;
//! loop {
//!     if let Some(pt) = touch.poll_point()? {
//!         log::info!("touch x={} y={}", pt.x, pt.y);
//!     }
//! }
//! ```

use std::cell::RefCell;
use std::rc::Rc;

use esp_idf_hal::i2c::I2cDriver;

use firmware_core::ui::orientation::Orientation;

#[cfg(feature = "board-heltec-v4")]
use esp_idf_hal::delay::FreeRtos;
#[cfg(feature = "board-heltec-v4")]
use esp_idf_hal::gpio::{Output, PinDriver};

/// Shared handle to the single I2C1 bus driver.
///
/// The GT911 touch controller (`0x5D`) and the T-Deck Plus keyboard
/// co-processor (`0x55`) both live on I2C1 (`Role::TouchSda` / `Role::TouchScl`).  Because
/// the UI runs as a single cooperative task, the bus is software-serialised:
/// each driver borrows the `RefCell` for the duration of one transaction and
/// releases it, so the borrows never overlap.  This `Rc<RefCell<…>>` lets both
/// [`TouchDriver`] and [`crate::ui::keyboard::KeyboardDriver`] hold the same
/// underlying `I2cDriver` without a second peripheral instance.
pub type I2cBus<'d> = Rc<RefCell<I2cDriver<'d>>>;

/// I2C address of the GT911 when INT is LOW at power-on (T-Deck Plus default).
///
/// Driver gating: the GT911 register map below is T-Deck-only. `touch.rs` is genuinely
/// shared (the `TouchPoint`/`TouchEvent`/`I2cBus` vocabulary every screen and
/// both drivers use), so the module declaration cannot be gated; the GT911
/// item set is gated instead, the same way `display.rs`'s `TDeckDisplay` is.
/// `TouchDriver` and the CHSC6x driver below were already gated per board.
#[cfg(not(feature = "board-heltec-v4"))]
pub const GT911_ADDR: u8 = 0x5D;
/// I2C address of the GT911 when INT is HIGH at power-on (alternate; not T-Deck Plus).
#[cfg(not(feature = "board-heltec-v4"))]
const GT911_ADDR_ALT: u8 = 0x14;

/// Status register address (2-byte big-endian register addressing on GT911).
#[cfg(not(feature = "board-heltec-v4"))]
const REG_STATUS: u16 = 0x814E;
/// First touch-point data register.
#[cfg(not(feature = "board-heltec-v4"))]
const REG_POINT0: u16 = 0x8150;
/// Bytes read per touch point from REG_POINT0 (x_lo/x_hi/y_lo/y_hi/size_lo/size_hi; track_id at 0x814F is excluded).
#[cfg(not(feature = "board-heltec-v4"))]
const BYTES_PER_POINT: usize = 6;

/// A single touch contact point (first finger only; we are touch-first but
/// single-touch for this UI).
#[derive(Clone, Copy, Debug)]
pub struct TouchPoint {
    /// X coordinate in display pixels (0 = left, 319 = right for 320-wide display).
    pub x: u16,
    /// Y coordinate in display pixels (0 = top, 239 = bottom for 240-tall display).
    pub y: u16,
    /// Contact area / pressure proxy.
    ///
    /// Read off the wire alongside x/y at zero extra I2C cost (same 6-byte
    /// `REG_POINT0` burst) but not consumed by any gesture logic yet — no
    /// long-press / force-touch disambiguation exists today. Kept rather than
    /// dropped: once discarded here it cannot be recovered from a later poll.
    #[allow(dead_code)]
    pub size: u16,
}

/// Touch event abstraction fed to the UI event dispatcher.
#[derive(Clone, Copy, Debug)]
pub struct TouchEvent {
    pub point: TouchPoint,
    pub kind: TouchKind,
}

// `TouchKind` is pure Rust with no I2C/hardware dependency — it now lives in
// `firmware_core::ui::touch` alongside `touch_wake_transition` (which
// matches against it), so its tests execute under `cargo test --workspace`
// (this crate is a detached, cross-compiled workspace — see `Cargo.toml`'s
// doc comment — so a `#[cfg(test)]` block written here would type-check but
// never run). This re-export keeps every existing call site
// (`TouchEvent { kind: TouchKind::Pressed, .. }`, etc.) resolving unchanged.
// See `docs/adr/0005-firmware-core-extraction.md`.
pub use firmware_core::ui::touch::TouchKind;

/// GT911 driver.
///
/// Owns the I2C bus.  Wrap in a `Mutex` if sharing between tasks (not required
/// for the cooperative single-thread model used here).
#[cfg(not(feature = "board-heltec-v4"))]
pub struct TouchDriver<'d> {
    i2c: I2cBus<'d>,
    /// Confirmed I2C address of the GT911 (0x5D or 0x14); resolved at init.
    addr: u8,
    /// Last known touch state: `Some(point)` = currently pressed.
    last: Option<TouchPoint>,
    /// `uptime_ms` of the most recent Pressed/Moved read (i.e. the last time
    /// `last` was set from a fresh, buffer-ready frame). Used by
    /// [`silence_implies_release`] to debounce the release-by-silence
    /// inference below — see that function's doc for why this exists.
    last_update_ms: u64,
}

#[cfg(not(feature = "board-heltec-v4"))]
impl<'d> TouchDriver<'d> {
    /// Create a new `TouchDriver` wrapping the given `I2cDriver`.
    ///
    /// Probes the GT911 at `0x5D` (T-Deck Plus default) and then `0x14`.
    /// Returns `Err` if neither address ACKs, preventing NAK-forever polling.
    ///
    /// # Address-select
    ///
    /// The GT911 has no software-accessible RST pin on the T-Deck Plus; the I2C
    /// address is fixed by the board hardware at power-on.  The probe write (2-byte
    /// register address to `REG_STATUS`) is the minimum transaction needed to
    /// confirm the device is present and ACKing before entering the poll loop.
    pub fn new(i2c: I2cBus<'d>) -> anyhow::Result<Self> {
        // Probe: write the 2-byte register address for REG_STATUS.  An I2C ACK
        // from the device confirms presence at that address.  This is an
        // address-presence check, not a full product-ID verification (reading
        // the 4-byte product ID at 0x8140 would confirm "9110" but adds round
        // trips for marginal gain — GT911 is the only device on I2C1 on this
        // board).  Try 0x5D first (T-Deck Plus holds INT LOW at power-on).
        let probe_bytes = [(REG_STATUS >> 8) as u8, REG_STATUS as u8];
        let addr = if i2c.borrow_mut().write(GT911_ADDR, &probe_bytes, 50).is_ok() {
            GT911_ADDR
        } else if i2c.borrow_mut().write(GT911_ADDR_ALT, &probe_bytes, 50).is_ok() {
            log::warn!(
                "GT911 found at 0x{:02X} (expected 0x{:02X}) — INT line may not have \
                 been LOW at power-on",
                GT911_ADDR_ALT,
                GT911_ADDR,
            );
            GT911_ADDR_ALT
        } else {
            anyhow::bail!(
                "GT911 not found at 0x{:02X} or 0x{:02X} — I2C bus error or device absent",
                GT911_ADDR,
                GT911_ADDR_ALT,
            );
        };
        log::info!("GT911 touch controller found at I2C 0x{:02X}", addr);
        Ok(TouchDriver { i2c, addr, last: None, last_update_ms: 0 })
    }

    /// The T-Deck has one fixed landscape frame; the GT911's raw→logical
    /// transform lives at the platform stage (`TouchTransformStage::Platform`)
    /// and is a compile-time constant there. This method exists only so
    /// `UiRuntime::apply_orientation` can call the same plumbing on both
    /// boards; the policy never requests another orientation here.
    pub fn set_ui_orientation(&mut self, orientation: Orientation) {
        debug_assert_eq!(
            orientation,
            Orientation::Landscape,
            "T-Deck touch is fixed to the landscape frame"
        );
    }

    /// Write a 2-byte register address (big-endian) then read `n` bytes.
    fn read_reg(&mut self, reg: u16, buf: &mut [u8]) -> anyhow::Result<()> {
        let addr_bytes = [(reg >> 8) as u8, reg as u8];
        let mut bus = self.i2c.borrow_mut();
        bus.write(self.addr, &addr_bytes, 50)?;
        bus.read(self.addr, buf, 50)?;
        Ok(())
    }

    /// Write a 2-byte register address followed by `data` bytes.
    fn write_reg(&mut self, reg: u16, data: &[u8]) -> anyhow::Result<()> {
        // Pack address + data into a single write (GT911 requires it).
        let mut buf = [0u8; 4];
        buf[0] = (reg >> 8) as u8;
        buf[1] = reg as u8;
        buf[2..2 + data.len()].copy_from_slice(data);
        self.i2c.borrow_mut().write(self.addr, &buf[..2 + data.len()], 50)?;
        Ok(())
    }

    /// Debounce window for the release-by-silence inference in `poll_event`
    /// (see that function's `status & 0x80 == 0` arm and
    /// [`silence_implies_release`]).
    ///
    /// The GT911 refreshes its buffer-ready bit roughly every ~10 ms while a
    /// finger is down. 40 ms comfortably exceeds that native refresh
    /// interval (plus I2C/bus-sharing jitter with the keyboard co-processor)
    /// while staying well under human perception of release lag.
    const SILENCE_RELEASE_DEBOUNCE_MS: u64 = 40;

    /// Poll for a single touch event.
    ///
    /// Returns `Ok(Some(event))` if a state change occurred (press, move,
    /// release), `Ok(None)` if no new data is available.
    ///
    /// Call this once per dispatcher loop iteration. While awake, ≥ every
    /// 20 ms is sufficient for smooth interactive response (a visual-latency
    /// budget, not a correctness one). While ASLEEP a HARDER, correctness
    /// bound applies: the GT911 does not queue events, so a physical tap
    /// whose entire press-then-release cycle completes between two polls is
    /// lost OUTRIGHT — the status register has already settled back to
    /// `touch_count == 0` with `self.last == None` by the next read, so this
    /// function returns `Ok(None)` having never observed the tap at all,
    /// not merely delayed it (M2-gate finding,
    /// `meshcadet-power-m2-gate-20260823-223120079`). The caller's asleep
    /// poll period (`firmware_core::ui::idle_tick::ASLEEP_IDLE_TICK_MS`)
    /// is therefore bound above by
    /// `firmware_core::ui::touch::GT911_MIN_RELIABLE_TAP_MS` — pinned by
    /// `idle_tick`'s own host test
    /// (`asleep_idle_tick_bounds_gt911_tap_loss`) — not by the 20 ms
    /// interactive-response figure above, which is looser and does not
    /// protect against this loss mode. `now_ms` is the caller's monotonic
    /// uptime clock (same clock as `UiRuntime::step`'s `now_ms`) — used only
    /// to debounce the release-by-silence inference below; it does not gate
    /// how often the caller may call this function.
    pub fn poll_event(&mut self, now_ms: u64) -> anyhow::Result<Option<TouchEvent>> {
        let mut status_buf = [0u8; 1];
        self.read_reg(REG_STATUS, &mut status_buf)?;
        let status = status_buf[0];

        // Buffer-ready bit: bit 7. Cleared means "no NEW frame since the last
        // read" — it does NOT mean "finger lifted" (that is reported
        // explicitly below via `touch_count == 0` on a buffer-ready frame).
        //
        // DEFECT FIX: this branch used
        // to treat "not ready" as an immediate release whenever a finger was
        // down (`self.last.is_some()`). That was harmless when `poll_event`
        // was called at most once per `UiRuntime::step()`, because ~20-50ms
        // elapsed between calls — comfortably longer than the GT911's own
        // ~10ms refresh interval, so "not ready" reliably meant "actually
        // released" by the time we asked again. A later drain-loop
        // rework calls `poll_event` back-to-back, microseconds apart, within
        // a single `step()` — far faster than the GT911 refreshes — so the
        // SAME still-held touch now reads "not ready" on the second call and
        // this branch synthesized a spurious Released while the finger was
        // still down. The very next real frame (still the same contact) then
        // read `self.last == None` and was reported as a fresh Pressed,
        // giving one physical tap two full press/release pairs — two Slint
        // `clicked` events, i.e. the doubled PIN digit. (That drain-loop
        // rework itself fixed a separate input-latency defect where dropped
        // events piled up faster than the loop drained them.)
        //
        // Fix: "not ready" alone must never assert a release. Only treat
        // prolonged silence (no fresh frame for `SILENCE_RELEASE_DEBOUNCE_MS`)
        // as an inferred release — a safety net for the rare case a lifted
        // finger never gets an explicit zero-count frame — via
        // `silence_implies_release`, a pure function so this decision is
        // host-testable independent of the I2C/hardware stack (same rationale
        // as `touch_wake_transition` in `ui/mod.rs`).
        if status & 0x80 == 0 {
            if let Some(last_pt) = self.last {
                if silence_implies_release(now_ms, self.last_update_ms, Self::SILENCE_RELEASE_DEBOUNCE_MS) {
                    self.last = None;
                    return Ok(Some(TouchEvent {
                        point: last_pt,
                        kind: TouchKind::Released,
                    }));
                }
            }
            return Ok(None);
        }

        let touch_count = status & 0x0F;

        // Clear buffer-ready flag immediately so the GT911 can write the next frame.
        self.write_reg(REG_STATUS, &[0x00])?;

        if touch_count == 0 {
            // Explicitly reported as no contacts (differs from "no new data").
            if let Some(last_pt) = self.last.take() {
                return Ok(Some(TouchEvent {
                    point: last_pt,
                    kind: TouchKind::Released,
                }));
            }
            return Ok(None);
        }

        // Read first touch point data (6 bytes): x_lo,x_hi,y_lo,y_hi,size_lo,size_hi.
        let mut pt_buf = [0u8; BYTES_PER_POINT];
        self.read_reg(REG_POINT0, &mut pt_buf)?;

        // REG_POINT0 (0x8150) = x_lo; layout: [x_lo, x_hi, y_lo, y_hi, size_lo, size_hi]
        // track_id lives at 0x814F, one byte before this window — it is NOT buf[0].
        let x = u16::from_le_bytes([pt_buf[0], pt_buf[1]]);
        let y = u16::from_le_bytes([pt_buf[2], pt_buf[3]]);
        let size = u16::from_le_bytes([pt_buf[4], pt_buf[5]]);

        let point = TouchPoint { x, y, size };
        let kind = if self.last.is_none() {
            TouchKind::Pressed
        } else {
            TouchKind::Moved
        };
        self.last = Some(point);
        self.last_update_ms = now_ms;

        Ok(Some(TouchEvent { point, kind }))
    }
}

// `silence_implies_release` is pure Rust with no I2C/hardware dependency —
// it now lives in `firmware_core::ui::touch` so its tests execute under
// `cargo test --workspace` (this crate is a detached, cross-compiled
// workspace — see `Cargo.toml`'s doc comment — so a `#[cfg(test)]` block
// written here would type-check but never run). Only `TouchDriver` (real
// I2C I/O) stays. See `docs/adr/0005-firmware-core-extraction.md`.
#[cfg(not(feature = "board-heltec-v4"))]
use firmware_core::ui::touch::silence_implies_release;

// ── CHSC6x driver (Heltec V4 TFT kit) ───────────────────────────────────────

/// Real I2C transport for the CHSC6x touch controller on the Heltec V4 TFT kit.
///
/// The wire decode, press/release debounce and raw→UI rotation transform are
/// `firmware_core::ui::chsc6x` (host-tested); this type owns only the bus, the
/// address probe and the reset pulse. Polling matches upstream's ~8 ms period
/// (the UI task's awake tick is 8 ms on this board — see `ui_task::UI_TICK_MS`).
///
/// # Rotation follows the active orientation, in both measured frames
///
/// The transform starts on the landscape `[IN-TREE]` value
/// (`CHSC6X_LANDSCAPE_UI_ROTATION = Deg270`) and
/// [`Self::set_ui_orientation`] switches it with the display's frame. Both
/// selections are measured by the four-corner tap test on the Heltec V4 R2
/// TFT kit: landscape `Deg270` as shipped, portrait `Deg0` after the guessed
/// `Deg180` was measured to be a 180° error (a tap on the visual top-left
/// activated the diagonally opposite target). See those constants' docs in
/// `firmware_core::ui::chsc6x`.
#[cfg(feature = "board-heltec-v4")]
pub type TouchDriver<'d> = Chsc6xTouchDriver<'d>;

#[cfg(feature = "board-heltec-v4")]
pub struct Chsc6xTouchDriver<'d> {
    i2c: I2cBus<'d>,
    addr: u8,
    debouncer: firmware_core::ui::chsc6x::Chsc6xDebouncer,
    transform: firmware_core::ui::chsc6x::Chsc6xTransform,
    /// Reset (GPIO44) is held HIGH after the init pulse — deasserted.
    _rst: PinDriver<'static, Output>,
    /// Bring-up log: print the first decoded frame (all 16 raw bytes) once.
    logged_first: bool,
    /// Touch-calibration instrumentation (`diagnostics` only): running
    /// min/max of every event's raw point since boot.
    #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
    diag_range: firmware_core::ui::chsc6x::Chsc6xRawRange,
    /// `now_ms` of the press currently being held, for the long-press
    /// summary. Cleared on release.
    #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
    diag_press_start_ms: Option<u64>,
    /// The summary is printed at most once per press.
    #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
    diag_summary_logged: bool,
}

#[cfg(feature = "board-heltec-v4")]
impl<'d> Chsc6xTouchDriver<'d> {
    /// Probe `0x2E`/`0x15`/`0x14`, pulse the kit's reset line, and construct
    /// the driver.
    pub fn new(i2c: I2cBus<'d>) -> anyhow::Result<Self> {
        use firmware_core::ui::chsc6x::{CHSC6X_PROBE_ADDRS, CHSC6X_READ_LEN, CHSC6X_REG_STATUS};

        // Reset pulse: GPIO44 LOW → HIGH, with the controller's documented
        // settle windows. The kit wires reset to this pin; it is not a strap.
        let mut rst = crate::board_pins::output(firmware_core::board::Role::TouchRst)?;
        rst.set_low()?;
        FreeRtos::delay_ms(10);
        rst.set_high()?;
        FreeRtos::delay_ms(50);

        let mut addr = None;
        for candidate in CHSC6X_PROBE_ADDRS {
            let mut probe = [0u8; CHSC6X_READ_LEN];
            let ok = {
                let mut bus = i2c.borrow_mut();
                bus.write(candidate, &[CHSC6X_REG_STATUS], 50).is_ok()
                    && bus.read(candidate, &mut probe, 50).is_ok()
            };
            if ok {
                addr = Some(candidate);
                break;
            }
        }
        let Some(addr) = addr else {
            anyhow::bail!(
                "CHSC6x not found at any of {:?} — I2C bus error or device absent",
                CHSC6X_PROBE_ADDRS,
            );
        };
        log::info!("CHSC6x touch controller found at I2C 0x{addr:02X}");

        Ok(Self {
            i2c,
            addr,
            debouncer: firmware_core::ui::chsc6x::Chsc6xDebouncer::new(),
            // Landscape until `set_ui_orientation` pins the active frame;
            // `UiRuntime::new` calls it before the first poll.
            transform: firmware_core::ui::chsc6x::Chsc6xTransform::default(),
            _rst: rst,
            logged_first: false,
            #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
            diag_range: firmware_core::ui::chsc6x::Chsc6xRawRange::new(),
            #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
            diag_press_start_ms: None,
            #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
            diag_summary_logged: false,
        })
    }

    /// Follow the display's active frame with the raw→logical transform.
    ///
    /// Landscape selects `Deg270` and portrait `Deg0` — both measured by the
    /// four-corner tap test on the R2 kit; see
    /// `firmware_core::ui::chsc6x::{CHSC6X_LANDSCAPE_UI_ROTATION,
    /// CHSC6X_PORTRAIT_UI_ROTATION}`. Portrait's identity is what replaced the
    /// guessed `Deg180`, whose taps landed on the diagonally opposite target.
    pub fn set_ui_orientation(&mut self, orientation: Orientation) {
        self.transform = firmware_core::ui::chsc6x::Chsc6xTransform::for_orientation(orientation);
        log::info!(
            "CHSC6x touch transform -> {:?} ({:?} logical)",
            self.transform.rotation,
            orientation
        );
    }

    /// One 16-byte status burst, then the debouncer/transform.
    ///
    /// A decode error (truncated/garbage/all-0xFF frame) is treated as no
    /// fresh contact and only feeds the release-by-silence path — it never
    /// produces a fabricated coordinate.
    pub fn poll_event(&mut self, now_ms: u64) -> anyhow::Result<Option<TouchEvent>> {
        use firmware_core::ui::chsc6x::{
            decode_sample, Chsc6xEncoding, CHSC6X_READ_LEN, CHSC6X_REG_STATUS,
        };

        let mut buf = [0u8; CHSC6X_READ_LEN];
        {
            let mut bus = self.i2c.borrow_mut();
            bus.write(self.addr, &[CHSC6X_REG_STATUS], 50)?;
            bus.read(self.addr, &mut buf, 50)?;
        }

        let report = match decode_sample(&buf, Chsc6xEncoding::Bits12Be) {
            Ok(report) => report,
            Err(error) => {
                log::debug!("chsc6x decode: {error}");
                let event = self.debouncer.poll_silence(now_ms);
                #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
                self.log_touch_diagnostics(now_ms, event);
                return Ok(event.map(|event| self.convert(event)));
            }
        };

        if !self.logged_first {
            self.logged_first = true;
            log::info!("chsc6x first frame: {report}");
            // Formatted in `firmware_core` so the line's numbers — in
            // particular `screen`, which must equal `screen_extent()` — are
            // pinned by a host test rather than by this argument list.
            let transform_line = self.transform.log_line();
            log::info!("{transform_line}");
        }

        let event = self.debouncer.update(now_ms, report.sample()).or_else(|| {
            // No fresh frame arrived at this poll (the caller polls on the
            // 8 ms UI tick, but a device may still miss one); infer a release
            // after the documented silence window.
            self.debouncer.poll_silence(now_ms)
        });
        #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
        self.log_touch_diagnostics(now_ms, event);
        Ok(event.map(|event| self.convert(event)))
    }

    /// Emit the touch-calibration diagnostic for one driver event, plus the
    /// long-press summary when it is due.
    ///
    /// Called on every poll (not only when an event is produced) so a held
    /// finger that neither moves nor releases still gets its summary at the
    /// threshold. The range is accumulated from reported events only — the
    /// same events the per-line `n=` counts — so the two fields agree.
    #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
    fn log_touch_diagnostics(
        &mut self,
        now_ms: u64,
        event: Option<firmware_core::ui::chsc6x::Chsc6xEvent>,
    ) {
        use firmware_core::ui::chsc6x::{
            format_calibration_summary, format_touch_event, long_press_summary_due,
            CHSC6X_LONG_PRESS_SUMMARY_MS,
        };

        if let Some(event) = event {
            self.diag_range.update(event.raw);
            match event.kind {
                TouchKind::Pressed => {
                    self.diag_press_start_ms = Some(now_ms);
                    self.diag_summary_logged = false;
                }
                TouchKind::Released => {
                    self.diag_press_start_ms = None;
                    self.diag_summary_logged = false;
                }
                TouchKind::Moved => {}
            }
            let line = format_touch_event(event.kind, event.raw, self.transform, &self.diag_range);
            self.emit_touch_diagnostic_line(&line);
        }

        if let Some(start_ms) = self.diag_press_start_ms {
            if !self.diag_summary_logged
                && long_press_summary_due(start_ms, now_ms, CHSC6X_LONG_PRESS_SUMMARY_MS)
            {
                let line = format_calibration_summary(self.transform, &self.diag_range);
                self.emit_touch_diagnostic_line(&line);
                self.diag_summary_logged = true;
            }
        }
    }

    /// Write one pre-formatted line straight to the console, without the
    /// ESP-IDF logger's timestamp/target header — the same contract as the
    /// boot board dump (see `firmware/src/board_diag.rs`). Under the shared
    /// serial-TX lock when that module exists (`hil` builds have no
    /// `serial_console`, but they also have no frame-TX thread).
    #[cfg(all(feature = "diagnostics", feature = "board-heltec-v4"))]
    fn emit_touch_diagnostic_line(&self, line: &str) {
        use std::io::Write as _;

        #[cfg(not(feature = "hil"))]
        let _tx = crate::serial_console::lock_tx();

        let stdout = std::io::stdout();
        let mut stdout = stdout.lock();
        let _ = stdout.write_all(line.as_bytes());
        let _ = stdout.write_all(b"\n");
        let _ = stdout.flush();
    }

    fn convert(&self, event: firmware_core::ui::chsc6x::Chsc6xEvent) -> TouchEvent {
        let (x, y) = self.transform.to_screen(event.raw);
        TouchEvent {
            point: TouchPoint {
                x: x as u16,
                y: y as u16,
                // CHSC6x has no contact-size field; 0 means "not reported",
                // not "zero pressure".
                size: 0,
            },
            kind: event.kind,
        }
    }
}
