// SPDX-License-Identifier: GPL-3.0-only
//! Thin re-export shim for the boot-time channel table (ADR-0019 §D1).
//!
//! The type, its RX fan-out and its TX resolution live in
//! [`firmware_core::channel_set`] so their tests execute under
//! `cargo test --workspace` (this crate's own `#[cfg(test)]` blocks type-check
//! but never run on host — see `docs/adr/0005-firmware-core-extraction.md`).
pub use firmware_core::channel_set::*;
