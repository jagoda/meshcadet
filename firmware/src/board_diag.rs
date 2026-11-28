// SPDX-License-Identifier: GPL-3.0-only
//! Boot-time board/pin-map diagnostic — `--features diagnostics` only.
//!
//! Prints one deterministic block, exactly once, from `main()` before
//! `run()` constructs any peripheral or spawns the UI task. The formatting
//! logic lives in [`firmware_core::board_diag`] so its tests execute under
//! `cargo test` (this detached, cross-compiled crate's own tests never run —
//! see `firmware/src/perf.rs` for the same split).
//!
//! # Why raw stdout, not the logger
//!
//! Every other diagnostics path uses `log::info!`, but the ESP-IDF logger
//! prepends a varying `I (<uptime>) <target>:` header to each record. That
//! would break the two properties this block exists for: `diff` between two
//! builds (timestamps differ) and `grep '^board:'` (the ESP-IDF prefix comes
//! first). The block is therefore written straight to the shared console
//! under [`crate::serial_console::lock_tx`] — the same mutex the logger hook
//! and binary frame TX use — so it cannot interleave with either. It runs in
//! `main()` before any worker/UI task exists, so the write is boot-time only
//! and cannot perturb the render deadline.
//!
//! # Current board selection
//!
//! [`COMPILED_BOARD`] is `crate::board_pins::BOARD` — the firmware's single board
//! selection point (ADR-0016 D3 slice (c)). This module deliberately owns no
//! copy of it: the dump must be derived from the same table the drivers bind,
//! or it proves nothing. The formatter itself is variant-generic and host-tested
//! across all five table variants and all three FEM states. Likewise
//! [`COMPILED_FEM`] is `None` because the T-Deck has no external FEM, and
//! [`REQUESTED_TX_DBM`] is `None` because there is no FEM PA path to check on
//! this board.

use std::io::Write as _;
use std::sync::Once;

#[cfg(feature = "board-heltec-v4")]
use firmware_core::board::FemMode;
use firmware_core::board_diag::{format_boot_diagnostic, FemState};

/// The board variant this firmware build targets.
///
/// Not a selection point of its own: it aliases the one in
/// [`crate::board_pins`]. Slice (d) changes that constant, and this dump follows
/// automatically.
const COMPILED_BOARD: firmware_core::board::BoardVariant = crate::board_pins::BOARD;

/// Runtime-detected FEM part + requested mode.
///
/// `None` for the T-Deck Plus, which has no external FEM. On the Heltec build
/// this is the measured KCT8103L in the mode the radio actually receives
/// (`FemMode::Pa22`), so the boot block cannot claim "no FEM" on a board whose
/// PA path is live.
#[cfg(not(feature = "board-heltec-v4"))]
const COMPILED_FEM: Option<FemState> = None;
#[cfg(feature = "board-heltec-v4")]
const COMPILED_FEM: Option<FemState> = Some(FemState::new(crate::board_pins::FEM, FemMode::Pa22));

/// Radio TX dBm to validate against the FEM path, if applicable.
///
/// `None` on the T-Deck: [`firmware_core::board::BoardProfile::has_fem_pa_path`]
/// is false, so the block prints `tx_dbm=none`. On the Heltec this is the value
/// actually programmed by `SetTxParams` (9 dBm for the KCT8103L), so the block
/// prints `requested=9 resolved=9` — the clamp's output, not its 22 dBm input
/// target.
#[cfg(not(feature = "board-heltec-v4"))]
const REQUESTED_TX_DBM: Option<u8> = None;
#[cfg(feature = "board-heltec-v4")]
const REQUESTED_TX_DBM: Option<u8> = Some(crate::radio::TX_POWER_DBM);

/// Print the board/pin diagnostic block once, best-effort.
///
/// The `Once` is a spam guard, not a substitute for the single call site in
/// `main()`: if a future refactor accidentally calls this from two tasks, the
/// second caller is a no-op. Console write errors are ignored — this is
/// boot-time diagnostics, never a reason to fail or delay boot.
pub fn print_boot_diagnostic() {
    static PRINTED: Once = Once::new();
    PRINTED.call_once(|| {
        let block = format_boot_diagnostic(COMPILED_BOARD, COMPILED_FEM, REQUESTED_TX_DBM);

        // HIL builds have no `serial_console` module (no binary frame TX), but
        // they also have no other threads running at this point in `main()`.
        #[cfg(not(feature = "hil"))]
        let _serial_tx = crate::serial_console::lock_tx();

        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(block.as_bytes());
        let _ = stdout.flush();
    });
}
