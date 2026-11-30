// SPDX-License-Identifier: GPL-3.0-only
//! `FRAME_EXPORT_HISTORY` reply policy — the pure half of `admin_server`'s
//! history-export arm.
//!
//! # The defect this closes
//!
//! The handler used to terminate the stream with `FRAME_RSP_HISTORY_DONE`
//! unconditionally: when the shared `HISTORY` handle held no store (history
//! store unavailable) *and* when `export_entries` itself returned an error,
//! the host received a perfectly well-formed **empty** export. "This device
//! has no history" and "this device cannot read its history" were the same
//! bytes on the wire, so a host (and a field capture) could not tell a
//! genuinely empty store from a flash fault. `FRAME_CLEAR_HISTORY` already
//! handles its equivalent cases with `RSP_ERROR(STORAGE_ERROR)`; export now
//! mirrors it.
//!
//! The firmware keeps the store lock, the `export_entries` call and the
//! serial writes (`FRAME_RSP_HISTORY_ENTRY` frames, then either
//! `FRAME_RSP_HISTORY_DONE` or `err::STORAGE_ERROR`); this module only
//! decides which of those two terminators the outcome requires.
//!
//! Note on partial streams: entries are streamed *while* `export_entries`
//! runs, so a read error can arrive after some `RSP_HISTORY_ENTRY` frames
//! were already sent. The reply is still `RSP_ERROR`, never a DONE — the
//! host's export loop treats `RSP_ERROR` as a hard failure (it decodes and
//! prints the device's message) and never mistakes a truncated stream for a
//! complete one.

/// What the admin server must send to terminate one history export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportOutcome {
    /// The store was present and the export completed. `entries` were
    /// streamed as `FRAME_RSP_HISTORY_ENTRY`; send `FRAME_RSP_HISTORY_DONE`.
    ///
    /// `entries == 0` is a legitimate, complete, **empty** export (a
    /// factory-fresh store) and still gets a DONE — that is the one case
    /// where DONE-with-no-entries is the truthful answer.
    Done { entries: u8 },
    /// The shared `HISTORY` handle held no store: reply
    /// `RSP_ERROR(STORAGE_ERROR)`.
    StoreUnavailable,
    /// `export_entries` returned an error (a real flash read fault): reply
    /// `RSP_ERROR(STORAGE_ERROR)`.
    ReadFailed,
}

/// Decide the terminator for one `FRAME_EXPORT_HISTORY` request.
///
/// `result` has the handler's own shape: `None` is `guard == None` (no store
/// installed), `Some(Ok(n))` is `export_entries`'s streamed-entry count, and
/// `Some(Err(_))` is its error. Generic over the error type so the caller can
/// pass `EspError` through without this pure module depending on esp-idf.
pub fn decide_export<E>(result: Option<Result<u8, E>>) -> ExportOutcome {
    match result {
        None => ExportOutcome::StoreUnavailable,
        Some(Ok(entries)) => ExportOutcome::Done { entries },
        Some(Err(_)) => ExportOutcome::ReadFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defect: an absent store used to look like an empty, successful
    /// export. It must now be a storage error.
    #[test]
    fn absent_store_is_a_storage_error_not_an_empty_done() {
        assert_eq!(decide_export::<()>(None), ExportOutcome::StoreUnavailable);
    }

    /// A read fault must not be indistinguishable from "no history".
    #[test]
    fn export_read_error_is_a_storage_error_not_an_empty_done() {
        assert_eq!(
            decide_export::<()>(Some(Err(()))),
            ExportOutcome::ReadFailed
        );
    }

    /// Zero entries from a *present, readable* store is the legitimate empty
    /// export and must stay a DONE.
    #[test]
    fn zero_entries_from_a_readable_store_is_a_done() {
        assert_eq!(
            decide_export::<()>(Some(Ok(0u8))),
            ExportOutcome::Done { entries: 0 }
        );
    }

    /// The count is carried through for the success log line.
    #[test]
    fn entry_count_is_carried_through() {
        assert_eq!(
            decide_export::<()>(Some(Ok(42u8))),
            ExportOutcome::Done { entries: 42 }
        );
    }
}
