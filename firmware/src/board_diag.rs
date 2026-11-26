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
//! The firmware crate has no board-selection seam yet: every build currently
//! targets the T-Deck Plus. [`COMPILED_BOARD`] is the single line the
//! board-seam task replaces with its selected [`BoardVariant`]; the formatter
//! itself is variant-generic and host-tested across all five table variants
//! and all three FEM states. Likewise [`COMPILED_FEM`] is `None` because the
//! T-Deck has no external FEM, and [`REQUESTED_TX_DBM`] is `None` because
//! there is no FEM PA path to check on this board.

use std::io::Write as _;
use std::sync::Once;

use firmware_core::board::BoardVariant;
use firmware_core::board_diag::{format_boot_diagnostic, FemState};

/// The board variant this firmware build targets.
///
/// See the module doc: today's only supported build is the T-Deck Plus. The
/// upcoming board-seam task owns replacing this constant with the selected
/// board; nothing else in this file needs to change.
const COMPILED_BOARD: BoardVariant = BoardVariant::TDeckPlus;

/// Runtime-detected FEM part + requested mode.
///
/// `None` for the T-Deck Plus, which has no external FEM. A board seam that
/// adds a FEM-capable board passes `Some(FemState::new(kind, requested_mode))`
/// once its GPIO2 probe has run.
const COMPILED_FEM: Option<FemState> = None;

/// Requested radio TX dBm to validate against the FEM path, if applicable.
///
/// `None` on the T-Deck: [`firmware_core::board::BoardProfile::has_fem_pa_path`]
/// is false, so the block prints `tx_dbm=none`.
const REQUESTED_TX_DBM: Option<u8> = None;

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
