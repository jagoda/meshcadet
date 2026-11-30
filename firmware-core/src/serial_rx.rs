// SPDX-License-Identifier: GPL-3.0-only
//! USB-Serial-JTAG host→device RX helpers: the boot-time pre-driver drain,
//! the client-facing "RX armed" marker, and rate-limited reporting of
//! undecodable host bytes.
//!
//! # The boot latch this drain exists to break
//!
//! A host can write a full USB OUT packet after the chip resets but before
//! `usb_serial_jtag_driver_install` runs. The peripheral holds that packet in
//! its RX FIFO and sets `SERIAL_OUT_RECV_PKT` / `serial_out_ep_data_avail`;
//! while the FIFO holds data it NAKs every later OUT packet. The ESP-IDF
//! install path then does
//! `usb_serial_jtag_ll_clr_intsts_mask(... | SERIAL_OUT_RECV_PKT)` **before**
//! it allocates the ISR, so the pending packet's receive flag is cleared
//! without the FIFO ever being read. No ISR runs for it, the FIFO stays full,
//! and RX is dead until the ROM bootloader resets the peripheral — while TX
//! keeps working. See espressif/arduino-esp32 issue #13138 (the identical
//! defect in `HWCDC::begin()`); the upstream-correct fix is to stop clearing
//! `SERIAL_OUT_RECV_PKT` in `usb_serial_jtag.c` so the ISR drains the pending
//! packet when the interrupt is enabled. This project's NOTICE policy forbids
//! patching or vendoring ESP-IDF, so the local fix reads the pending FIFO in
//! the install path before it switches VFS to the driver.
//!
//! [`PreDriverRxDrain`] is that bounded read loop, parameterised over the
//! byte source so the cap/termination logic is testable on the host. The
//! firmware supplies the actual reads: the VFS polling path (which reads the
//! hardware FIFO directly via `usb_serial_jtag_ll_read_rxfifo`) before
//! `esp_vfs_usb_serial_jtag_use_driver`, then the driver ring buffer
//! afterwards for anything the ISR latched during install.
//!
//! The cap is [`PRE_DRIVER_RX_DRAIN_CAP_BYTES`]. While a stuck packet occupies
//! the peripheral FIFO no further OUT packet is accepted, so a genuinely
//! pre-driver backlog is at most one 64-byte USB full-speed packet; the cap
//! also bounds a misbehaving source so the boot path can never spin.
//!
//! # The readiness marker is a client-facing contract
//!
//! [`HOST_RX_ARMED_MARKER`] is emitted on the device log **after** the drain
//! completes and **before** any host frame can be expected to be handled. Host
//! clients that may write during boot must wait for that exact line before
//! sending their first frame. This is not merely a diagnostic log line: the
//! web provisioner's connect sequence depends on the literal substring, so it
//! must not be reworded, re-cased, or have extra text appended on the same
//! line.
//!
//! # Undecodable host bytes
//!
//! [`UndecodableRxWindow`] backs `admin_server`'s rate-limited warning when
//! bytes arrive that do not decode to a valid frame (a bad CRC, a magic
//! mismatch, an oversized length, or a partial frame discarded when the RX
//! buffer fills). Without it those bytes are discarded silently, which is
//! exactly how a stalled inbound stream used to look like "the device ignores
//! us". The first event in a window is logged immediately; further events are
//! counted and summarised at most once per
//! [`UNDECODABLE_RX_LOG_INTERVAL_MS`], with the first bytes of the first
//! candidate in that window. A candidate that could contain a channel-secret
//! frame is redacted using the same policy as `provisioning_server`'s raw-RX
//! diagnostic (see [`crate::prov_diag`]).

use crate::prov_diag;

/// Exact text of the host-facing readiness marker.
///
/// **Client-facing contract.** A host client that can write before the
/// firmware has installed its USB-Serial-JTAG driver must wait until this
/// exact substring appears on the device log before sending its first frame.
/// Do not change the wording without changing every client in lockstep.
pub const HOST_RX_ARMED_MARKER: &str = "serial: host RX armed";

/// Hard cap on bytes discarded by the boot-time pre-driver drain.
///
/// A blocked peripheral holds at most one USB full-speed packet (64 bytes)
/// in its RX FIFO — every later OUT packet is NAKed while that one is
/// pending — so 64 is the entire backlog this drain can possibly recover.
/// The cap also makes the loop's termination independent of how the byte
/// source behaves, so a misbehaving endpoint cannot spin the boot path.
pub const PRE_DRIVER_RX_DRAIN_CAP_BYTES: usize = 64;

/// Size of the fixed buffer needed to hex-encode a full drain or anomaly
/// sample without allocating.
pub const MAX_HEX_CHARS: usize = PRE_DRIVER_RX_DRAIN_CAP_BYTES * 2;

/// Maximum number of leading bytes captured for an undecodable-RX warning.
pub const RX_SAMPLE_BYTES: usize = 16;

/// Minimum spacing between rate-limited undecodable-RX warnings.
pub const UNDECODABLE_RX_LOG_INTERVAL_MS: u64 = 5_000;

/// Bounded, allocation-free collector for the bytes read out of the
/// USB-Serial-JTAG RX path during the driver install path.
///
/// Call [`Self::read_until_idle`] once per byte source (hardware FIFO before
/// the VFS switch, driver ring after it). Each call keeps filling the same
/// fixed buffer, so the total across sources is still bounded by
/// [`PRE_DRIVER_RX_DRAIN_CAP_BYTES`].
#[derive(Debug)]
pub struct PreDriverRxDrain {
    bytes: [u8; PRE_DRIVER_RX_DRAIN_CAP_BYTES],
    len: usize,
}

impl Default for PreDriverRxDrain {
    fn default() -> Self {
        Self::new()
    }
}

impl PreDriverRxDrain {
    pub const fn new() -> Self {
        Self {
            bytes: [0; PRE_DRIVER_RX_DRAIN_CAP_BYTES],
            len: 0,
        }
    }

    /// Bytes collected so far (never more than the cap).
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The collected bytes, in arrival order.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Remaining cap budget before further reads are refused.
    pub fn remaining(&self) -> usize {
        PRE_DRIVER_RX_DRAIN_CAP_BYTES - self.len
    }

    /// Read from `read` until it returns 0 (idle/error) or the hard cap is
    /// reached. Returns how many bytes this call added.
    ///
    /// `read` is passed the unused tail of the collector and returns the
    /// number of bytes it wrote there. A zero return is the only idle signal;
    /// a source that always claims bytes still terminates at the cap.
    pub fn read_until_idle<F>(&mut self, mut read: F) -> usize
    where
        F: FnMut(&mut [u8]) -> usize,
    {
        let start = self.len;
        while self.len < PRE_DRIVER_RX_DRAIN_CAP_BYTES {
            let n = read(&mut self.bytes[self.len..]);
            if n == 0 {
                break;
            }
            // Defensive clamp: even a source that reports more than it was
            // given can never move `len` past the cap.
            self.len += n.min(PRE_DRIVER_RX_DRAIN_CAP_BYTES - self.len);
        }
        self.len - start
    }
}

/// Lower-case hex encode `bytes` into `out`, returning the encoded string
/// slice. Returns `None` if `out` is too small (callers size it with
/// [`MAX_HEX_CHARS`]).
pub fn hex_lower_into<'a>(bytes: &[u8], out: &'a mut [u8]) -> Option<&'a str> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let needed = bytes.len().checked_mul(2)?;
    if out.len() < needed {
        return None;
    }
    for (i, &byte) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(byte >> 4) as usize];
        out[i * 2 + 1] = HEX[(byte & 0x0f) as usize];
    }
    core::str::from_utf8(&out[..needed]).ok()
}

/// One rate-limited undecodable-RX report: how much was discarded and the
/// leading bytes of the first candidate in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndecodableRxSummary {
    events: u32,
    bytes: u32,
    sample: [u8; RX_SAMPLE_BYTES],
    sample_len: usize,
    redacted: bool,
}

impl UndecodableRxSummary {
    /// Number of decode/resync/flush events aggregated into this report.
    pub fn events(&self) -> u32 {
        self.events
    }

    /// Number of bytes discarded across those events.
    pub fn bytes(&self) -> u32 {
        self.bytes
    }

    /// Leading bytes of the first candidate in the window (truncated to
    /// [`RX_SAMPLE_BYTES`]); empty if the first event had no candidate bytes.
    pub fn sample(&self) -> &[u8] {
        &self.sample[..self.sample_len]
    }

    /// True when the window's sample must not be hex-dumped because it can
    /// contain a channel-secret frame.
    pub fn redacted(&self) -> bool {
        self.redacted
    }
}

/// Rate-limited accumulator for bytes that arrived but did not decode to a
/// valid frame.
#[derive(Debug)]
pub struct UndecodableRxWindow {
    last_emit_ms: Option<u64>,
    pending_events: u32,
    pending_bytes: u32,
    sample: [u8; RX_SAMPLE_BYTES],
    sample_len: usize,
    redacted: bool,
}

impl Default for UndecodableRxWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl UndecodableRxWindow {
    pub const fn new() -> Self {
        Self {
            last_emit_ms: None,
            pending_events: 0,
            pending_bytes: 0,
            sample: [0; RX_SAMPLE_BYTES],
            sample_len: 0,
            redacted: false,
        }
    }

    /// Record `discarded_bytes` undecodable bytes from `candidate` (the head
    /// of the RX buffer at the point of rejection). Returns a summary when
    /// the rate-limit window permits a log line, else `None`.
    ///
    /// The first event after construction (or after the interval) logs
    /// immediately; subsequent events are counted until the next window.
    pub fn record(
        &mut self,
        now_ms: u64,
        discarded_bytes: u32,
        candidate: &[u8],
    ) -> Option<UndecodableRxSummary> {
        if discarded_bytes == 0 {
            return None;
        }

        if self.sample_len == 0 {
            let n = candidate.len().min(RX_SAMPLE_BYTES);
            self.sample[..n].copy_from_slice(&candidate[..n]);
            self.sample_len = n;
        }
        // Sticky for the window: if any candidate could be secret-bearing,
        // the window's sample must be redacted, even if the first one was not.
        self.redacted |= prov_diag::buffer_holds_secret_bearing_frame(candidate);
        self.pending_events = self.pending_events.saturating_add(1);
        self.pending_bytes = self.pending_bytes.saturating_add(discarded_bytes);

        let due = match self.last_emit_ms {
            None => true,
            Some(last) => now_ms.saturating_sub(last) >= UNDECODABLE_RX_LOG_INTERVAL_MS,
        };
        if !due {
            return None;
        }

        let summary = UndecodableRxSummary {
            events: self.pending_events,
            bytes: self.pending_bytes,
            sample: self.sample,
            sample_len: self.sample_len,
            redacted: self.redacted,
        };
        self.last_emit_ms = Some(now_ms);
        self.pending_events = 0;
        self.pending_bytes = 0;
        self.sample = [0; RX_SAMPLE_BYTES];
        self.sample_len = 0;
        self.redacted = false;
        Some(summary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::provisioning::{FRAME_ADD_CHANNEL, PROV_MAGIC};

    #[test]
    fn readiness_marker_is_the_exact_client_contract() {
        // Do not "fix" this literal: host clients match on it verbatim.
        assert_eq!(HOST_RX_ARMED_MARKER, "serial: host RX armed");
    }

    #[test]
    fn drain_is_empty_when_source_is_idle() {
        let mut drain = PreDriverRxDrain::new();
        let added = drain.read_until_idle(|_| 0);
        assert_eq!(added, 0);
        assert!(drain.is_empty());
        assert_eq!(drain.len(), 0);
        assert_eq!(drain.bytes(), &[]);
        assert_eq!(drain.remaining(), PRE_DRIVER_RX_DRAIN_CAP_BYTES);
    }

    #[test]
    fn drain_collects_split_reads_in_arrival_order() {
        let source = [0x4du8, 0x43, 0x01];
        let mut pos = 0usize;
        let mut drain = PreDriverRxDrain::new();
        let added = drain.read_until_idle(|buf| {
            // Two bytes, then one, then idle — a source that never fills the
            // whole tail in one call.
            let n = buf.len().min(2).min(source.len() - pos);
            buf[..n].copy_from_slice(&source[pos..pos + n]);
            pos += n;
            n
        });
        assert_eq!(added, 3);
        assert_eq!(drain.bytes(), &[0x4d, 0x43, 0x01]);
        assert_eq!(drain.remaining(), PRE_DRIVER_RX_DRAIN_CAP_BYTES - 3);
    }

    #[test]
    fn drain_never_exceeds_the_cap_even_if_the_source_never_idles() {
        let mut calls = 0usize;
        let mut drain = PreDriverRxDrain::new();
        let added = drain.read_until_idle(|buf| {
            calls += 1;
            // Always claims one more byte than it was given: the defensive
            // clamp must still stop at the cap.
            buf.fill(0xaa);
            buf.len() + 1
        });
        assert_eq!(added, PRE_DRIVER_RX_DRAIN_CAP_BYTES);
        assert_eq!(drain.len(), PRE_DRIVER_RX_DRAIN_CAP_BYTES);
        assert_eq!(drain.remaining(), 0);
        assert_eq!(calls, 1, "one full-buffer callback is all the cap allows");
        assert!(drain.bytes().iter().all(|&b| b == 0xaa));
    }

    #[test]
    fn cap_counts_across_sources_not_per_source() {
        // Mirrors the install path: FIFO drain first, driver-ring drain second.
        let mut drain = PreDriverRxDrain::new();
        let mut first_source_done = false;
        drain.read_until_idle(|buf| {
            if first_source_done {
                return 0;
            }
            first_source_done = true;
            buf[..60].fill(0x11);
            60
        });
        let added = drain.read_until_idle(|buf| {
            let n = buf.len().min(10);
            buf[..n].fill(0x22);
            n
        });
        assert_eq!(added, 4);
        assert_eq!(drain.len(), PRE_DRIVER_RX_DRAIN_CAP_BYTES);
        assert_eq!(drain.bytes()[59], 0x11);
        assert_eq!(drain.bytes()[60], 0x22);
        assert_eq!(drain.bytes()[63], 0x22);
    }

    #[test]
    fn drain_hits_cap_after_exactly_cap_one_byte_reads() {
        let mut calls = 0usize;
        let mut drain = PreDriverRxDrain::new();
        let added = drain.read_until_idle(|buf| {
            calls += 1;
            buf[0] = calls as u8;
            1
        });
        assert_eq!(added, PRE_DRIVER_RX_DRAIN_CAP_BYTES);
        assert_eq!(calls, PRE_DRIVER_RX_DRAIN_CAP_BYTES);
        assert_eq!(drain.len(), PRE_DRIVER_RX_DRAIN_CAP_BYTES);
    }

    #[test]
    fn hex_lower_encodes_every_nibble() {
        let mut out = [0u8; MAX_HEX_CHARS];
        let bytes = [0x00, 0x0f, 0xa5, 0xff, 0x4d, 0x43];
        assert_eq!(hex_lower_into(&bytes, &mut out).unwrap(), "000fa5ff4d43");
    }

    #[test]
    fn hex_lower_encodes_empty_input_as_empty_string() {
        let mut out = [0u8; MAX_HEX_CHARS];
        assert_eq!(hex_lower_into(&[], &mut out).unwrap(), "");
    }

    #[test]
    fn hex_lower_requires_exactly_two_bytes_of_output_per_byte() {
        let bytes = [0xde, 0xad, 0xbe, 0xef];
        let mut out = [0u8; 8];
        assert_eq!(hex_lower_into(&bytes, &mut out).unwrap(), "deadbeef");

        let mut too_small = [0u8; 7];
        assert_eq!(hex_lower_into(&bytes, &mut too_small), None);
    }

    #[test]
    fn hex_lower_fits_a_full_cap_drain_without_allocating() {
        let bytes = [0xabu8; PRE_DRIVER_RX_DRAIN_CAP_BYTES];
        let mut out = [0u8; MAX_HEX_CHARS];
        let encoded = hex_lower_into(&bytes, &mut out).unwrap();
        assert_eq!(encoded.len(), MAX_HEX_CHARS);
        assert!(encoded.bytes().all(|b| b == b'a' || b == b'b'));
    }

    #[test]
    fn first_undecodable_event_logs_immediately_with_its_sample() {
        let mut window = UndecodableRxWindow::new();
        let summary = window
            .record(1_000, 1, &[0x00, 0x01, 0x02])
            .expect("first event must log immediately");
        assert_eq!(summary.events(), 1);
        assert_eq!(summary.bytes(), 1);
        assert_eq!(summary.sample(), &[0x00, 0x01, 0x02]);
        assert!(!summary.redacted());
    }

    #[test]
    fn later_events_are_counted_then_summarised_after_the_interval() {
        let mut window = UndecodableRxWindow::new();
        assert!(window.record(1_000, 1, b"a").is_some());
        assert!(window.record(1_001, 1, b"b").is_none());
        assert!(window.record(4_999, 2, b"c").is_none());

        let summary = window
            .record(6_000, 1, b"d")
            .expect("interval elapsed — summary must be emitted");
        assert_eq!(summary.events(), 3);
        assert_eq!(summary.bytes(), 4);
        // Sample is from the first suppressed event, not the latest one.
        assert_eq!(summary.sample(), b"b");
    }

    #[test]
    fn zero_discarded_bytes_does_not_open_a_window() {
        let mut window = UndecodableRxWindow::new();
        assert!(window.record(1_000, 0, b"ignored").is_none());
        // The first real event still logs immediately.
        assert!(window.record(1_001, 1, b"real").is_some());
    }

    #[test]
    fn sample_is_truncated_to_the_fixed_size() {
        let mut window = UndecodableRxWindow::new();
        let candidate = [0x5au8; RX_SAMPLE_BYTES + 8];
        let summary = window.record(1_000, 1, &candidate).unwrap();
        assert_eq!(summary.sample().len(), RX_SAMPLE_BYTES);
        assert_eq!(summary.sample(), &candidate[..RX_SAMPLE_BYTES]);
    }

    #[test]
    fn secret_bearing_candidate_redacts_the_whole_window() {
        let mut window = UndecodableRxWindow::new();
        // First event is plain noise; the second is an ADD_CHANNEL header
        // (whose payload is raw channel-secret bytes), so the window's
        // retained sample must still be redacted.
        assert!(window.record(1_000, 1, b"noise").is_some());
        assert!(window
            .record(
                1_001,
                1,
                &[PROV_MAGIC[0], PROV_MAGIC[1], FRAME_ADD_CHANNEL, 0x00]
            )
            .is_none());
        let summary = window.record(6_000, 1, b"x").unwrap();
        assert!(summary.redacted());
    }
}
