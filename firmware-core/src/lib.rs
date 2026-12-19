// SPDX-License-Identifier: GPL-3.0-only
//! Firmware logic decoupled from `esp-idf-*`/Slint — pure Rust, `std`,
//! depends only on [`protocol`].
//!
//! # Why this crate exists
//!
//! `firmware/` is a **detached** Cargo workspace (its own `[workspace]` table
//! in `firmware/Cargo.toml`) because it cross-compiles for
//! `xtensa-esp32s3-espidf` under the Espressif `esp` toolchain — see the root
//! `Cargo.toml`'s doc comment. That keeps the fast host lane (`cargo test`,
//! `clippy`, `fmt`) free of the ESP-IDF sysroot, but it also means every
//! `#[cfg(test)]` block written *inside* `firmware/src/**` type-checks but
//! never **executes**: `firmware`'s `[[bin]]` sets `harness = false`, and
//! nothing at the repo root ever builds the detached workspace. A large and
//! growing share of firmware logic is, in fact, pure Rust with no hardware
//! dependency at all — dispatcher/dedup logic, the PIN-menu state machine,
//! the notification model, NMEA/battery/config parsing and codecs — and its
//! tests sat compile-only, never run, for as long as the detached-workspace
//! split existed.
//!
//! `firmware-core` follows the *exact* pattern [`protocol`] already
//! established: a root-workspace member that is **also** a `path` dependency
//! of the detached `firmware` crate. It compiles for host (so its tests
//! execute under `cargo test --workspace`) **and** for `xtensa-esp32s3-espidf`
//! (as a firmware dependency) — plain Rust + `std` has no target-specific
//! surface to break either way.
//!
//! Each module here is the pure-logic half of a firmware module that also has
//! an impure, hardware-owning half left behind in `firmware/src/`:
//!
//! | This crate       | Firmware hardware/Slint half (stays in `firmware/src/`)        |
//! |-------------------|----------------------------------------------------------------|
//! | [`advert`]        | `admin_server.rs`'s `FRAME_QUERY_ADVERT` handler (NVS read/write of the last-issued timestamp, the serial write); `advert_ts_store.rs` (the NVS store itself) |
//! | [`admin_set`]     | `admin_server.rs`'s persisting `SET_*` arms (the `EspNvs` writes themselves) |
//! | [`config_store`]  | `config_store::{is_provisioned, load_provisioned_config, save_provisioned_config, clear_provisioned_flag}` (`EspNvs` read/write) |
//! | [`device_info`]   | `provisioning_server.rs`'s and `admin_server.rs`'s `FRAME_QUERY_DEVICE_INFO` arms (the serial write) |
//! | [`dispatcher`]    | *(none — this module is already 100% pure)*                    |
//! | [`pin_menu`]      | *(none — this module is already 100% pure)*                    |
//! | [`notification`]  | `ui::BuzzerDriver` (I2S tone playback)                          |
//! | [`perf`]          | `firmware/src/main.rs`'s dispatcher-loop timers + `vTaskGetRunTimeStats()` FFI call; `ui::UiRuntime`'s input-to-first-paint field (I2S/SPI/FreeRTOS-owned clock reads, both `--features diagnostics` only) |
//! | [`room_session`]  | `firmware/src/main.rs`'s room-contact RX/TX dispatch + a small dedicated NVS store for learned session state (radio TX enqueue, RX routing, flash I/O) |
//! | [`rx_frame`]      | `firmware/src/main.rs::on_receive`'s call site (radio RX buffer ownership, payload dispatch to the per-type handlers) |
//! | [`room_admin`]    | `admin_server.rs`'s `FRAME_ADD_ROOM`/`FRAME_DEL_ROOM`/`FRAME_QUERY_ROOMS` arms and `provisioning_server.rs`'s equivalent staging arms (NVS persist, the serial write) |
//! | [`update_admin`]  | `admin_server.rs`'s and `provisioning_server.rs`'s `FRAME_UPDATE_CONTACT`/`FRAME_UPDATE_CHANNEL`/`FRAME_UPDATE_ROOM` arms (NVS persist, live policy sync, the serial write) |
//! | [`history_admin`] | `admin_server.rs`'s `FRAME_EXPORT_HISTORY` arm (the streamed `RSP_HISTORY_ENTRY`/`DONE`/`RSP_ERROR` serial writes, the flash store behind them) |
//! | [`prov_diag`]     | `provisioning_server.rs`'s `run()` raw-RX hex-dump diagnostic (the USB-serial read loop itself), and `admin_server.rs`'s rate-limited undecodable-RX warning (`serial_rx` consumes the same redaction policy) |
//! | [`serial_rx`]     | `firmware/src/main.rs`'s step-1.5 USB-Serial-JTAG pre-driver RX drain + readiness marker, and `admin_server.rs`'s undecodable-RX rate-limit window (the VFS/driver reads and `log::*` calls themselves) |
//! | [`region_scope`]  | `firmware/src/main.rs`'s boot-time scope derivation + every outbound flood frame builder (radio TX enqueue); `firmware/src/region_store.rs` (the NVS store itself) |
//! | [`region_admin`]  | `provisioning_server.rs`'s and `admin_server.rs`'s `FRAME_SET_REGION`/`FRAME_QUERY_REGION` arms (NVS persist, the serial write) |
//! | [`rx_loop_guard`] | `admin_server.rs`'s and `provisioning_server.rs`'s `run()` `TruncatedFrame`-arm RX-buffer-full flush guard (the USB-serial read loop + `log::warn!` itself) |
//! | [`radio_wait`]    | `radio.rs`'s `GpioDio1Wait` (GPIO ISR subscribe + FreeRTOS task notification) |
//! | [`ui::gps_status`]| `ui::screens::gps_status::GpsStatusScreen` (the `slint!{}` view) |
//! | [`ui::contact_list`] | `ui::screens::contact_list::{ContactListScreen, ContactItem}` (the `slint!{}` view) |
//! | [`ui::admin_menu`] | `ui::screens::admin_menu::AdminMenuScreen` (the `slint!{}` view) |
//! | [`ui::message_view`] | `ui::screens::message_view::{MessageViewScreen, MessageItem}` (the `slint!{}` view) |
//! | [`ui::compose`]   | `ui::screens::compose::ComposeScreen` (the `slint!{}` view)     |
//! | [`ui::touch`]     | `ui::touch::TouchDriver` (GT911 I2C driver)                     |
//! | [`ui::keyboard`]  | `ui::keyboard::KeyboardDriver` + `key_text` (Slint `Key`-coupled; see that module's doc) |
//! | [`ui::flush_window`] | `firmware/src/ui/display.rs` (the `Display::set_pixels` SPI write + a `debug_assert!` that names, but does not enforce, the in-frame window invariant) |
//! | [`ui::theme`]     | *(none — this module is already 100% pure)*                    |
//! | [`gps`]           | `gps::GpsDriver` (UART1, baud probing, NVS baud cache)          |
//! | [`gnss_power`]   | `firmware::gnss_power` (the three control-line `PinDriver`s + the `FreeRtos` settle waits; the level/order/init decisions are all here) |
//! | [`inbound_dm`]    | *(none — this module is already 100% pure)*                    |
//! | [`inbound_replay`] | `firmware/src/main.rs`'s `handle_dm` gate + `inbound_replay_store.rs` (a small dedicated per-contact NVS store) |
//! | [`battery`]       | `battery::BatteryDriver` (ADC1 sampling)                        |
//! | [`board`]         | *(none yet — pure pin/profile data; firmware still owns all GPIO setup)* |
//! | [`interrupt_budget`] | *(none — pure boot-order ledger; the allocations themselves are in `firmware/src/main.rs` + ESP-IDF)* |
//! | [`heltec_probe`]  | `firmware/src/heltec_probe.rs` (`--features heltec-probe` only): the GPIO/I2C/SPI2 hardware half of the one-flash board-identify probe |
//! | [`runtime_settings_store`] | `runtime_settings_store::{load, save}` (`EspNvs`)     |
//! | [`lock_store`]    | `lock_store::{load, save}` (`EspNvs`, `mc_lock` namespace)      |
//! | [`ui::lock`]      | *(none yet — the Slint lock screen + `UiRuntime` wiring is a later campaign phase)* |
//! | [`signal_tracker`] | rx-tap in `firmware/src/main.rs` + the Slint `SignalMeter` widget (`ui/signal_meter.slint`, glue in [`ui::signal_meter`]) |
//!
//! `firmware/src/<module>.rs` re-consumes the moved logic via a thin
//! `pub use firmware_core::<module>::*;` shim, so every existing call site
//! (`crate::gps::FixState`, `crate::dispatcher::DuplicateFilter`, …) resolves
//! completely UNCHANGED — this is a behavior-preserving move, not a rewrite.
//!
//! See `docs/adr/0005-firmware-core-extraction.md` for the full design
//! record. This crate is the first of several planned extraction passes
//! moving more of `firmware`'s pure logic out from behind the detached
//! workspace boundary.

pub mod admin_set;
pub mod advert;
pub mod battery;
pub mod battery_heltec;
pub mod board;
/// Boot-time board/pin-map diagnostic formatting — `diagnostics` only.
#[cfg(feature = "diagnostics")]
pub mod board_diag;
pub mod channel_set;
pub mod config_backup;
pub mod config_store;
pub mod device_info;
pub mod dispatcher;
pub mod gnss_power;
pub mod gps;
/// `heltec-probe` hardware-identify build: output formatting + verdicts.
#[cfg(feature = "heltec-probe")]
pub mod heltec_probe;
pub mod history_admin;
pub mod inbound_dm;
pub mod inbound_replay;
/// Board interrupt-budget ledger (boot-order `esp_intr_alloc` inventory +
/// headroom) — see the module doc.
pub mod interrupt_budget;
pub mod lock_store;
pub mod notif_admin;
pub mod notification;
pub mod perf;
pub mod pin_menu;
pub mod prov_diag;
pub mod psram_seam;
pub mod radio_wait;
pub mod region_admin;
pub mod region_scope;
pub mod room_admin;
pub mod room_session;
pub mod runtime_settings_store;
pub mod rx_frame;
pub mod rx_loop_guard;
/// USB-Serial-JTAG RX boot drain, readiness marker and undecodable-byte
/// reporting — see the module doc.
pub mod serial_rx;
pub mod signal_tracker;
pub mod ui;
pub mod update_admin;
