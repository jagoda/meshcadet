// SPDX-License-Identifier: GPL-3.0-only
//! MeshCadet admin CLI (`meshcadet`).
//!
//! Connects to a MeshCadet device over USB-serial and provisions / inspects it.
//! Physical USB possession is the authentication factor (ADR-0001 §4).
//!
//! # Usage
//!
//! ```text
//! meshcadet --port /dev/ttyUSB0 status
//! meshcadet --port /dev/ttyUSB0 identity
//! meshcadet --port /dev/ttyUSB0 identity --set-name "Alex's MeshCadet"
//! meshcadet gen-channel-secret --bits 256
//! meshcadet --port /dev/ttyUSB0 add-contact --pubkey <HEX64> --name "Alice" --telemetry
//! meshcadet --port /dev/ttyUSB0 update-contact --pubkey <HEX64> --telemetry
//! meshcadet --port /dev/ttyUSB0 update-contact --pubkey <HEX64> --name "Alice Renamed"
//! meshcadet --port /dev/ttyUSB0 add-channel --secret <HEX64> --name "family" --primary
//! meshcadet --port /dev/ttyUSB0 update-channel --secret <HEX64> --name "family-renamed"
//! meshcadet --port /dev/ttyUSB0 add-room --pubkey <HEX64> --name "Lobby" --password-stdin
//! meshcadet --port /dev/ttyUSB0 update-room --pubkey <HEX64> --name "Lobby Renamed"
//! meshcadet --port /dev/ttyUSB0 list-rooms
//! meshcadet --port /dev/ttyUSB0 set-notif-defaults --visual --audible
//! meshcadet --port /dev/ttyUSB0 set-region --name seattle
//! meshcadet --port /dev/ttyUSB0 set-region --clear
//! meshcadet --port /dev/ttyUSB0 set-pin --pin 1234
//! meshcadet --port /dev/ttyUSB0 commit
//! meshcadet --port /dev/ttyUSB0 reset-pin --pin 5678
//! meshcadet --port /dev/ttyUSB0 set-lock-pin --pin 4321
//! meshcadet --port /dev/ttyUSB0 lock-config --enable --timeout 300
//! meshcadet --port /dev/ttyUSB0 lock-status
//! meshcadet --port /dev/ttyUSB0 reset-lock-pin --pin 0000
//! meshcadet --port /dev/ttyUSB0 clear-history
//! ```
//!
//! The screen-lock PIN (`set-lock-pin`/`reset-lock-pin`) is **distinct from
//! the admin PIN** (`set-pin`/`reset-pin`) — one unlocks the screen after
//! the idle timeout trips, the other opens the on-device admin menu.
//! `reset-lock-pin` is the deliberate recovery path when the lock PIN has
//! been forgotten and the screen cannot be unlocked from the device itself.
//!
//! `gen-channel-secret` is the one exception to "every command needs
//! `--port`": it never touches the device, so it works standalone (see
//! example above).

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use clap::{ArgAction, Parser, Subcommand};
use host::session::Session;
use host::status_format::format_board;
use host::transport::SerialTransport;

// ── CLI shape ─────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "meshcadet",
    about = "MeshCadet admin CLI — USB-serial provisioning, identity readout, and PIN reset",
    long_about = None,
    version
)]
struct Cli {
    /// USB-serial port path (e.g. /dev/ttyUSB0, /dev/ttyACM0, COM3).
    ///
    /// Required for every command except `gen-channel-secret`, which is a
    /// pure-local CSPRNG operation with no device round trip.
    #[arg(short, long)]
    port: Option<String>,

    /// Serial baud rate.
    #[arg(short, long, default_value = "115200")]
    baud: u32,

    #[command(subcommand)]
    cmd: Cmd,
}

/// Channel-secret strength for [`Cmd::GenChannelSecret`], matching the two
/// widths [`parse_channel_secret_hex`] accepts.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum SecretBits {
    #[value(name = "128")]
    Bits128,
    #[value(name = "256")]
    Bits256,
}

impl SecretBits {
    /// Secret length in bytes: 16 for 128-bit, 32 for 256-bit.
    fn byte_len(self) -> usize {
        match self {
            SecretBits::Bits128 => 16,
            SecretBits::Bits256 => 32,
        }
    }
}

#[derive(Subcommand, Debug, Clone)]
enum Cmd {
    /// Query device provisioning status and identity.
    Status,

    /// Read device identity and print a scannable MeshCore contact QR code,
    /// plus the device's signed self-advert "card".
    ///
    /// Prints TWO contact formats, sourced differently and meant for
    /// different consumers:
    /// - Format A: `meshcore://contact/add?name=...&public_key=...&type=1` +
    ///   its QR code. This is what the official MeshCore companion app
    ///   scans; built locally from the identity readout.
    /// - Format B: `meshcore://<hex-encoded card>`, the device's own signed
    ///   self-advert ("biz card") fetched fresh over serial (`FRAME_QUERY_ADVERT`
    ///   / `FRAME_RSP_ADVERT`) — this device is the only source, since the
    ///   signature requires its Ed25519 private key, which never leaves it.
    ///   This is the format `meshcore-cli import_contact` (alias `ic`) expects.
    Identity {
        /// Display name to embed in the contact URI for THIS invocation only
        /// (does not persist). Defaults to the device's persisted name (see
        /// `--set-name`), or `MeshCadet-<hash>` if none is set.
        #[arg(long)]
        name: Option<String>,

        /// Persist a new device display name to the device (NVS-backed
        /// identity store) before reading identity back. Survives a reboot.
        /// Max 32 bytes UTF-8. Pass an empty string ("") to clear the stored
        /// name.
        #[arg(long = "set-name")]
        set_name: Option<String>,

        /// Print ONLY Format B's bare `meshcore://<hex>` card URI to stdout —
        /// no label, no Format A, no QR, no trailing commentary — so it can
        /// be piped directly, e.g.
        /// `meshcore-cli import_contact "$(meshcadet ... identity --raw)"`.
        #[arg(long, action = ArgAction::SetTrue)]
        raw: bool,
    },

    /// List the device's configured contacts (name + pubkey + telemetry flag).
    ///
    /// Enumerates the in-progress provisioning staging set; run before `commit`
    /// alongside `add-contact` / `del-contact` to verify the configured list.
    ListContacts,

    /// List the device's configured channels (name + channel hash + key length).
    ///
    /// The `primary` column is the **default channel** — the channel compose
    /// opens on. The column header keeps the legacy flag name for script
    /// compatibility. Every provisioned channel sends and receives.
    ListChannels,

    /// Add a contact to the device.
    AddContact {
        /// Contact Ed25519 public key — 64 hex characters (32 bytes).
        #[arg(long)]
        pubkey: String,

        /// Display name shown on screen (optional; defaults to routing hash if absent).
        #[arg(long)]
        name: Option<String>,

        /// Allow this contact to pull telemetry (GPS location) from the device.
        #[arg(long, action = ArgAction::SetTrue)]
        telemetry: bool,
    },

    /// Remove a contact from the device.
    DelContact {
        /// Contact Ed25519 public key — 64 hex characters.
        #[arg(long)]
        pubkey: String,
    },

    /// Update an existing contact in place (telemetry and/or display name).
    ///
    /// Identifies the contact by its full public key and preserves every
    /// unspecified field (pubkey, role, room extras, other contacts). At
    /// least one of `--name`, `--telemetry`, or `--no-telemetry` must be
    /// supplied. Telemetry changes apply to the live radio policy gate
    /// immediately (no reboot); a rename persists immediately and is visible
    /// to `list-contacts`, with the on-device list refreshing at next boot.
    UpdateContact {
        /// Contact Ed25519 public key — 64 hex characters.
        #[arg(long)]
        pubkey: String,

        /// New display name (at most 32 bytes UTF-8); pass an empty string
        /// ("") to clear the stored name. Omit to preserve the current name.
        #[arg(long)]
        name: Option<String>,

        /// Allow this existing contact to pull telemetry (GPS location).
        /// Mutually exclusive with `--no-telemetry`.
        #[arg(long, action = ArgAction::SetTrue, conflicts_with = "no_telemetry")]
        telemetry: bool,

        /// Disallow telemetry pulls from this existing contact. Mutually
        /// exclusive with `--telemetry`.
        #[arg(long = "no-telemetry", action = ArgAction::SetTrue, conflicts_with = "telemetry")]
        no_telemetry: bool,
    },

    /// Add (or replace) a channel on the device.
    ///
    /// The channel secret crosses the USB link in the clear — correct and
    /// intentional, the cable is the authentication (see ADR-0001 §4) — but
    /// it must not leak anywhere else: not in shell history, not in `ps`,
    /// not in `--help`, not in an echoed confirmation or error message.
    /// Supply it via `--secret-file`, `--secret-env`, or `--secret-stdin`
    /// where practical; `--secret` exists for scriptability but is recorded
    /// in shell history (and briefly visible in process listings on most
    /// OSes). Omit all four to be prompted.
    AddChannel {
        /// Channel secret — 32 hex chars (128-bit / 16-byte) or 64 hex chars
        /// (256-bit / 32-byte), given directly on the command line. Exposed
        /// in shell history (and briefly visible in process listings on
        /// most OSes); prefer one of the other --secret-* sources. Mutually
        /// exclusive with them.
        #[arg(long)]
        secret: Option<String>,

        /// Read the channel secret from a file (its trailing newline, if
        /// any, is stripped). Mutually exclusive with the other --secret-*
        /// sources.
        #[arg(long = "secret-file", value_name = "PATH")]
        secret_file: Option<PathBuf>,

        /// Read the channel secret from the named environment variable.
        /// Mutually exclusive with the other --secret-* sources.
        #[arg(long = "secret-env", value_name = "VAR")]
        secret_env: Option<String>,

        /// Read the channel secret as one line from stdin (trailing
        /// newline stripped). Mutually exclusive with the other --secret-*
        /// sources.
        #[arg(long = "secret-stdin", action = ArgAction::SetTrue)]
        secret_stdin: bool,

        /// Channel name shown on screen.
        #[arg(long)]
        name: Option<String>,

        /// Mark this channel as the default: the channel compose opens on.
        /// Every provisioned channel sends and receives.
        #[arg(long, action = ArgAction::SetTrue)]
        primary: bool,

        /// Print a `meshcadet://channel/add?name=...&secret=...` share URI
        /// after a successful add, for the device(s) that should join this
        /// channel. Opt-in: the URI embeds the channel secret, exactly like
        /// `--secret` on argv, so it is printed only here and never by
        /// `list-channels`. It is deliberately NOT a MeshCore
        /// `meshcore://contact/add` URI — a channel secret has no slot in
        /// that upstream format (ADR-0019 §D9b); a MeshCore companion must
        /// ignore the unknown `meshcadet://` scheme rather than mis-parse it.
        #[arg(long = "share-uri", action = ArgAction::SetTrue)]
        share_uri: bool,
    },

    /// Remove a channel from the device.
    ///
    /// The channel secret must match exactly what was passed to
    /// `add-channel` — see that command's exposure note; the same
    /// `--secret-file`/`--secret-env`/`--secret-stdin` sources (and
    /// interactive prompt) apply here.
    DelChannel {
        /// Channel secret — 32 hex chars (128-bit) or 64 hex chars
        /// (256-bit), given directly on the command line; must match
        /// exactly what was passed to add-channel. Exposed in shell
        /// history (and briefly visible in process listings on most
        /// OSes); prefer one of the other --secret-* sources. Mutually
        /// exclusive with them.
        #[arg(long)]
        secret: Option<String>,

        /// Read the channel secret from a file (its trailing newline, if
        /// any, is stripped). Mutually exclusive with the other --secret-*
        /// sources.
        #[arg(long = "secret-file", value_name = "PATH")]
        secret_file: Option<PathBuf>,

        /// Read the channel secret from the named environment variable.
        /// Mutually exclusive with the other --secret-* sources.
        #[arg(long = "secret-env", value_name = "VAR")]
        secret_env: Option<String>,

        /// Read the channel secret as one line from stdin (trailing
        /// newline stripped). Mutually exclusive with the other --secret-*
        /// sources.
        #[arg(long = "secret-stdin", action = ArgAction::SetTrue)]
        secret_stdin: bool,
    },

    /// Rename an existing channel in place without remove/re-add.
    ///
    /// Identified by its full 32-byte secret (the same identity `del-channel`
    /// uses; the secret is never echoed in status/error output and is never
    /// accepted on argv unless you choose `--secret` — prefer the file/env/
    /// stdin sources above). The channel secret, key length, and default
    /// (`primary`) flag are preserved. Pass an empty string to clear the name.
    UpdateChannel {
        /// Channel secret — 32 hex chars (128-bit) or 64 hex chars
        /// (256-bit), given directly on the command line. Exposed in shell
        /// history; prefer one of the other --secret-* sources. Mutually
        /// exclusive with them.
        #[arg(long)]
        secret: Option<String>,

        /// Read the channel secret from a file (trailing newline stripped).
        #[arg(long = "secret-file", value_name = "PATH")]
        secret_file: Option<PathBuf>,

        /// Read the channel secret from the named environment variable.
        #[arg(long = "secret-env", value_name = "VAR")]
        secret_env: Option<String>,

        /// Read the channel secret as one line from stdin (trailing newline
        /// stripped).
        #[arg(long = "secret-stdin", action = ArgAction::SetTrue)]
        secret_stdin: bool,

        /// New channel name (at most 32 bytes UTF-8); pass "" to clear it.
        #[arg(long)]
        name: String,
    },

    /// Generate a CSPRNG channel secret and print it as hex.
    ///
    /// Uses `OsRng` (matches the RNG `firmware`/`protocol` already use for
    /// identity key material) — never hand-type a channel secret, since
    /// `parse_channel_secret_hex` only validates hex-ness and length, not
    /// entropy. Output is exactly the hex format `add-channel --secret-stdin`
    /// / `del-channel --secret-stdin` expect (lowercase, no `0x` prefix, one
    /// line), so it composes directly via a pipe:
    ///
    /// ```text
    /// meshcadet gen-channel-secret --bits 256 \
    ///   | meshcadet --port /dev/ttyUSB0 add-channel --secret-stdin --name family --primary
    /// ```
    ///
    /// Pipe it — do not capture it into a shell variable and hand it back on
    /// the command line. A command-substituted argument still lands on
    /// argv, which is visible to every other user via `ps`/`/proc/<pid>/cmdline`
    /// for as long as the process runs, exactly the exposure
    /// `--secret-file`/`--secret-env`/`--secret-stdin` exist to avoid (see
    /// `AddChannel`'s doc comment). `--secret-stdin` reads a single line, so
    /// a straight pipe from this command's one-line stdout is the canonical
    /// composition.
    ///
    /// Does not require `--port` — this never touches the device.
    GenChannelSecret {
        /// Secret strength: 128-bit (32 hex chars) or 256-bit (64 hex chars).
        #[arg(long)]
        bits: SecretBits,
    },

    /// List the device's configured room-server contacts (pubkey + name +
    /// sync/permission state).
    ///
    /// A room is stored as a contact with `role = room` (see
    /// `docs/adr/0002-provisioning-wire-format.md` §7); this listing is
    /// scoped to rooms only, so it never has to be filtered client-side. It
    /// never includes the guest password — the device does not echo it back.
    ListRooms,

    /// Add (or replace) a room-server contact: pubkey, display name, and a
    /// guest password.
    ///
    /// The guest password crosses the USB link in the clear — correct and
    /// intentional, the cable is the authentication (see ADR-0001 §4) — but
    /// it must not leak anywhere else: not in shell history, not in `ps`,
    /// not in `--help`, not in an echoed confirmation or error message.
    /// Supply it via `--password-file`, `--password-env`, or
    /// `--password-stdin` where practical; `--password` exists for
    /// scriptability but is recorded in shell history (and briefly visible
    /// in process listings on most OSes). Omit all four to be prompted.
    AddRoom {
        /// Room server Ed25519 public key — 64 hex characters (32 bytes).
        #[arg(long)]
        pubkey: String,

        /// Display name shown on screen (optional; defaults to routing hash if absent).
        #[arg(long)]
        name: Option<String>,

        /// Guest password, given directly on the command line. Exposed in
        /// shell history; prefer one of the other --password-* sources.
        /// Mutually exclusive with them.
        #[arg(long)]
        password: Option<String>,

        /// Read the guest password from a file (its trailing newline, if
        /// any, is stripped). Mutually exclusive with the other
        /// --password-* sources.
        #[arg(long = "password-file", value_name = "PATH")]
        password_file: Option<PathBuf>,

        /// Read the guest password from the named environment variable.
        /// Mutually exclusive with the other --password-* sources.
        #[arg(long = "password-env", value_name = "VAR")]
        password_env: Option<String>,

        /// Read the guest password as one line from stdin (trailing newline
        /// stripped) — e.g. `echo -n "$PW" | meshcadet ... add-room
        /// --password-stdin ...`. Mutually exclusive with the other
        /// --password-* sources.
        #[arg(long = "password-stdin", action = ArgAction::SetTrue)]
        password_stdin: bool,
    },

    /// Remove a room-server contact from the device.
    DelRoom {
        /// Room server Ed25519 public key — 64 hex characters (32 bytes).
        #[arg(long)]
        pubkey: String,
    },

    /// Rename an existing room-server contact in place without remove/re-add.
    ///
    /// Identified by its full public key; preserves the room's role, guest
    /// password, learned sync/session extras, and every other contact.
    UpdateRoom {
        /// Room server Ed25519 public key — 64 hex characters (32 bytes).
        #[arg(long)]
        pubkey: String,

        /// New display name (at most 32 bytes UTF-8); pass "" to clear it.
        #[arg(long)]
        name: String,
    },

    /// Set notification defaults (what happens on message receipt before the user changes them).
    SetNotifDefaults {
        /// Enable visual notifications (screen flash / LED).
        #[arg(long, action = ArgAction::SetTrue)]
        visual: bool,

        /// Enable audible notifications (buzzer / speaker).
        #[arg(long, action = ArgAction::SetTrue)]
        audible: bool,
    },

    /// Set or clear the device's MeshCore region scope.
    ///
    /// Region scoping is configured only from this CLI and the web
    /// provisioner — there is deliberately no on-device control (ADR-0015).
    /// A configured region makes outbound flood traffic carry upstream
    /// transport codes derived from the name. **A region on a mesh that is
    /// not region-managed causes total silence: traffic is dropped at the
    /// first hop.** Use `--clear` to return to plain unscoped flood
    /// emission. Names are 1-31 bytes of upstream region characters
    /// (`-`, `#`, digits, `A` and above); a leading `$` (private region) is
    /// rejected because upstream has no private keystore implementation.
    SetRegion {
        /// Region name. A leading '#' is kept; a bare name is treated as
        /// the public hashtag region '#' + name when deriving the key.
        /// Mutually exclusive with `--clear`.
        #[arg(long, conflicts_with = "clear")]
        name: Option<String>,

        /// Clear the configured region, returning the device to plain
        /// unscoped flood emission. Mutually exclusive with `--name`.
        #[arg(long, action = ArgAction::SetTrue, conflicts_with = "name")]
        clear: bool,
    },

    /// Set the admin PIN (used to access the on-device admin menu).
    ///
    /// The PIN crosses the USB link in the clear — correct and intentional,
    /// the cable is the authentication (see ADR-0001 §4) — but it must not
    /// leak anywhere else: not in shell history, not in `ps`, not in
    /// `--help`, not in an echoed confirmation or error message. Supply it
    /// via `--pin-file`, `--pin-env`, or `--pin-stdin` where practical;
    /// `--pin` exists for scriptability but is recorded in shell history
    /// (and briefly visible in process listings on most OSes). Omit all
    /// four to be prompted.
    SetPin {
        /// PIN string (UTF-8, max 16 bytes), given directly on the command
        /// line. Exposed in shell history (and briefly visible in process
        /// listings on most OSes); prefer one of the other --pin-*
        /// sources. Mutually exclusive with them.
        #[arg(long)]
        pin: Option<String>,

        /// Read the PIN from a file (its trailing newline, if any, is
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-file", value_name = "PATH")]
        pin_file: Option<PathBuf>,

        /// Read the PIN from the named environment variable. Mutually
        /// exclusive with the other --pin-* sources.
        #[arg(long = "pin-env", value_name = "VAR")]
        pin_env: Option<String>,

        /// Read the PIN as one line from stdin (trailing newline
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-stdin", action = ArgAction::SetTrue)]
        pin_stdin: bool,
    },

    /// Commit provisioning: persist config to flash.
    ///
    /// Run this after all contacts, channels, and settings have been provisioned.
    /// On a first-boot device the firmware reboots into the mesh after committing;
    /// on an already-provisioned device it re-persists live config without rebooting.
    Commit,

    /// Reset the admin PIN (physical USB possession is the auth factor).
    ///
    /// Equivalent to set-pin but clearly named for the recovery flow. The
    /// same exposure note and --pin-file/--pin-env/--pin-stdin sources
    /// (and interactive prompt) apply here.
    ResetPin {
        /// New PIN string (UTF-8, max 16 bytes), given directly on the
        /// command line. Exposed in shell history (and briefly visible in
        /// process listings on most OSes); prefer one of the other
        /// --pin-* sources. Mutually exclusive with them.
        #[arg(long)]
        pin: Option<String>,

        /// Read the PIN from a file (its trailing newline, if any, is
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-file", value_name = "PATH")]
        pin_file: Option<PathBuf>,

        /// Read the PIN from the named environment variable. Mutually
        /// exclusive with the other --pin-* sources.
        #[arg(long = "pin-env", value_name = "VAR")]
        pin_env: Option<String>,

        /// Read the PIN as one line from stdin (trailing newline
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-stdin", action = ArgAction::SetTrue)]
        pin_stdin: bool,
    },

    /// Set the screen-lock PIN (used to unlock the device's screen after the
    /// idle timeout trips) — **distinct from the admin PIN** set by
    /// `set-pin`/`reset-pin`. Entering the admin PIN does not unlock the
    /// screen, and entering the lock PIN does not open the admin menu.
    ///
    /// The PIN crosses the USB link in the clear — correct and intentional,
    /// the cable is the authentication (see ADR-0001 §4) — but it must not
    /// leak anywhere else: not in shell history, not in `ps`, not in
    /// `--help`, not in an echoed confirmation or error message. Supply it
    /// via `--pin-file`, `--pin-env`, or `--pin-stdin` where practical;
    /// `--pin` exists for scriptability but is recorded in shell history
    /// (and briefly visible in process listings on most OSes). Omit all
    /// four to be prompted.
    ///
    /// The PIN must be exactly 4 ASCII digits — rejected locally, before any
    /// byte reaches the port, if it is not (in addition to, never instead
    /// of, the device's own decode-path rejection).
    SetLockPin {
        /// PIN string — exactly 4 ASCII digits, given directly on the
        /// command line. Exposed in shell history (and briefly visible in
        /// process listings on most OSes); prefer one of the other --pin-*
        /// sources. Mutually exclusive with them.
        #[arg(long)]
        pin: Option<String>,

        /// Read the PIN from a file (its trailing newline, if any, is
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-file", value_name = "PATH")]
        pin_file: Option<PathBuf>,

        /// Read the PIN from the named environment variable. Mutually
        /// exclusive with the other --pin-* sources.
        #[arg(long = "pin-env", value_name = "VAR")]
        pin_env: Option<String>,

        /// Read the PIN as one line from stdin (trailing newline
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-stdin", action = ArgAction::SetTrue)]
        pin_stdin: bool,
    },

    /// Reset the screen-lock PIN (physical USB possession is the auth
    /// factor) — the deliberate recovery path when the lock PIN has been
    /// forgotten and the screen cannot be unlocked from the device itself.
    ///
    /// Equivalent to `set-lock-pin` but clearly named for the recovery
    /// flow. **Distinct from the admin PIN** reset by `reset-pin` — see
    /// `set-lock-pin`'s note. The same exposure note and
    /// --pin-file/--pin-env/--pin-stdin sources (and interactive prompt)
    /// apply here, as does the 4-ASCII-digit requirement.
    ResetLockPin {
        /// New PIN string — exactly 4 ASCII digits, given directly on the
        /// command line. Exposed in shell history (and briefly visible in
        /// process listings on most OSes); prefer one of the other
        /// --pin-* sources. Mutually exclusive with them.
        #[arg(long)]
        pin: Option<String>,

        /// Read the PIN from a file (its trailing newline, if any, is
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-file", value_name = "PATH")]
        pin_file: Option<PathBuf>,

        /// Read the PIN from the named environment variable. Mutually
        /// exclusive with the other --pin-* sources.
        #[arg(long = "pin-env", value_name = "VAR")]
        pin_env: Option<String>,

        /// Read the PIN as one line from stdin (trailing newline
        /// stripped). Mutually exclusive with the other --pin-* sources.
        #[arg(long = "pin-stdin", action = ArgAction::SetTrue)]
        pin_stdin: bool,
    },

    /// Set the screen-lock's enable/disable state and idle timeout.
    ///
    /// Exactly one of `--enable`/`--disable` is required. `--timeout` is
    /// required with `--enable` (there is no sensible "keep the previous
    /// timeout" default over this stateless CLI) and refused with
    /// `--disable` — omit it, since a disabled lock has no idle-timeout to
    /// speak of.
    LockConfig {
        /// Enable the screen lock. Requires `--timeout`. Mutually
        /// exclusive with `--disable`.
        #[arg(long, action = ArgAction::SetTrue, conflicts_with = "disable")]
        enable: bool,

        /// Disable the screen lock. Mutually exclusive with `--enable` and
        /// `--timeout`.
        #[arg(long, action = ArgAction::SetTrue, conflicts_with = "enable")]
        disable: bool,

        /// Idle-timeout seconds before the lock trips (only meaningful, and
        /// only accepted, with `--enable`). Must be in
        /// `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S` (15..=3600) — refused
        /// locally, before any byte reaches the port, with the bound named,
        /// if out of range. Never silently clamped on the host side.
        #[arg(long, conflicts_with = "disable")]
        timeout: Option<u16>,
    },

    /// Read back the device's current screen-lock configuration: enabled
    /// state, idle timeout, and whether a lock PIN is currently set. Never
    /// prints the PIN itself — the device never echoes it back.
    LockStatus,

    /// Export conversation history from the device (oldest-first).
    ///
    /// Prints a header row followed by one fixed-width, left-aligned entry
    /// per line: `idx  timestamp  type  from  text`.
    ExportHistory,

    /// Clear ALL persisted message history on the device.
    ///
    /// Erases every sent and received message across every conversation —
    /// both DM contacts and channels — from the device's flash-backed history
    /// store. The erase takes effect on flash immediately; the device's live
    /// on-screen conversation views are only refreshed by a reboot (they hold
    /// an in-memory copy hydrated at boot — see
    /// `docs/adr/0002-provisioning-wire-format.md`'s `CLEAR_HISTORY`
    /// amendment). Reboot the device afterward to see the cleared state.
    ClearHistory,

    /// Export the device's complete logical configuration as an unencrypted
    /// `.mcbk` backup (contacts, channels, room entries, room guest
    /// passwords, active runtime settings, device name, region, screen-lock
    /// PIN, admin PIN). The Ed25519 identity seed/private key and message
    /// history are NOT included.
    ///
    /// The backup contains secret material (channel secrets, room guest
    /// passwords, admin PIN, lock PIN). It is written only to `--output`
    /// with mode 0600 via a sibling temp file and atomic rename; its bytes
    /// are never printed to stdout/stderr.
    ExportConfig {
        /// Destination `.mcbk` file path.
        #[arg(long)]
        output: PathBuf,
        /// Overwrite `--output` if it already exists (default: refuse).
        #[arg(long, action = ArgAction::SetTrue)]
        force: bool,
    },

    /// Restore a `.mcbk` backup to the device, replacing the whole
    /// configuration (contacts, channels, rooms, runtime settings, device
    /// name, region, admin PIN, lock PIN). The device keeps its own Ed25519
    /// identity/seed and message history is neither imported nor cleared.
    ///
    /// The file is validated locally before any frame is sent. Because this
    /// replaces the entire configuration, confirmation is required unless
    /// `--yes` is passed; non-TTY stdin is refused without `--yes`. The
    /// device writes a NVS journal and reboots to apply atomically.
    ImportConfig {
        /// Source `.mcbk` backup file path.
        #[arg(long)]
        input: PathBuf,
        /// Skip the interactive whole-config replacement confirmation.
        #[arg(long, action = ArgAction::SetTrue)]
        yes: bool,
    },
}

// ── Entry point ───────────────────────────────────────────────────────────────

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    // `gen-channel-secret` is a pure-local CSPRNG operation — it never
    // touches the device, so it must run before (and without) the
    // `--port`-gated transport open below. `bits` is `Copy`, so this only
    // reads `cli.cmd`'s discriminant + copies that field; it does not move
    // `cli.cmd`, which the `match` below still owns in full.
    if let Cmd::GenChannelSecret { bits } = cli.cmd {
        return gen_channel_secret(bits);
    }

    let port = cli
        .port
        .as_deref()
        .context("--port is required for this command")?;
    // Diagnostic timing marker, not gated behind a verbosity flag (matches
    // this file's existing unconditional `eprintln!` warnings elsewhere):
    // `SerialTransport::open` (which includes the mandatory post-open
    // `port.clear(ClearBuffer::Input)`) is the ONLY call in this program's
    // entire startup-to-response path that is not bounded by `Session`'s
    // 500ms-per-attempt/10s-total retry deadlines (`host/src/session.rs`) —
    // every `Transport::recv` after this point is capped at the 100ms
    // per-read timeout `SerialTransport::open` itself sets
    // (`host/src/transport.rs`). If this CLI is ever reported to hang with
    // NO output at all — not even this line — that pins the hang inside
    // `open()`/`clear()` (OS/USB-driver layer) rather than anywhere
    // `Session`'s own deadline logic reaches; printing after a successful
    // open, by contrast, means a report of a further hang points at a
    // mechanism this deadline-bounded design does not currently explain.
    let open_started = std::time::Instant::now();
    let transport = SerialTransport::open(port, cli.baud)?;
    eprintln!(
        "host CLI: serial port opened in {:?}",
        open_started.elapsed()
    );

    // Round 7 claimed a `SendTimedOut` here meant the `open()` above had
    // itself triggered a USB re-enumeration, and retried by reopening the
    // port in-process. Round 8 (`meshcadet-connect-wedge-round8-host-usb-
    // endpoint-state`, kernel evidence: `journalctl -k` shows NO enumeration
    // event across a web connect that reproduces this wedge) REFUTES that
    // mechanism and retracts the reopen recovery: reopening the same
    // `cdc_acm` node does not rebuild the kernel's per-device USB/cdc_acm
    // state, so a same-process reopen cannot recover a wedged port. No
    // reliable in-process OR out-of-process recovery is currently known —
    // see `SendTimedOut`'s `Display` impl (`host/src/transport.rs`) for what
    // is and is not established. No retry is attempted here; the error
    // (stating what is actually known, without prescribing an unproven
    // remedy) propagates straight out.
    let mut session = Session::new(transport);
    run_command(&mut session, cli.cmd)
}

/// Execute one already-parsed CLI subcommand against an open `session`.
fn run_command(session: &mut Session<SerialTransport>, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Status => {
            let s = session.query_status()?;
            println!("provisioned : {}", s.provisioned);
            // Board is a separate, OPTIONAL query/response pair (not a status
            // payload field), so it gets its own short budget and a degraded
            // line instead of failing the whole readout: firmware that
            // predates FRAME_QUERY_DEVICE_INFO answers silence when
            // provisioned. See `format_board`.
            println!(
                "board       : {}",
                format_board(&session.query_device_info())
            );
            println!("pubkey      : {}", hex::encode(s.pubkey));
            println!("pub_hash    : 0x{:02X}", s.pubkey[0]);
            println!("contacts    : {}", s.contact_count);
            println!("channels    : {}", s.channel_count);
            // Region is a separate query/response pair (not a status-payload
            // trailing field) so it can evolve independently. A device that
            // predates FRAME_QUERY_REGION answers RSP_ERROR/unknown; surface
            // that as an explicit status line rather than failing the whole
            // readout.
            match session.query_region() {
                Ok(r) if r.name_len == 0 => println!("region      : (none — unscoped flood)"),
                Ok(r) => println!(
                    "region      : {}",
                    String::from_utf8_lossy(&r.name[..r.name_len as usize])
                ),
                Err(e) => println!("region      : (query failed: {e})"),
            }
            // Mirrors the on-device admin-menu GPS status view: fix state,
            // coordinates + age, and clock-sync state + age. Status/display
            // only — there is no GPS control surface on either side.
            println!("gps fix     : {}", format_gps_fix(&s));
            println!("gps coords  : {}", format_gps_coords(&s));
            println!("gps clock   : {}", format_gps_clock(&s));
            // Mirrors the on-device admin-menu battery display and the radio
            // telemetry RESPONSE — all three derive from the same
            // `battery::BatteryStatus` reading (see firmware `battery` module docs).
            println!("battery     : {}", format_battery(&s));
            // Coarse bucket mirroring the on-device header indicator/
            // admin-menu row — see `format_battery_level`'s doc.
            println!("battery level : {}", format_battery_level(&s));
            // Diagnostic-only raw ADC millivolts (2026-07-05 ADC-calibration
            // investigation) — the live, unfrozen voltage, for comparing
            // against a multimeter / the charger's LED across charge states.
            // NOTE: on this board USB carries both the CLI UART and charge
            // power, so this line is ALWAYS taken with the charger's
            // contaminated rail on the pin while a cable is attached to read
            // it — it can never show a clean battery voltage as built.
            println!("battery raw : {}", format_battery_raw_mv(&s));
            // Held last-unplugged raw millivolts (2026-07-05
            // full-anchor-and-held-raw-exposure work) — frozen the instant
            // charging starts, so THIS is the contamination-free reading:
            // unplug, wait a moment, replug just to read this value, and it
            // reports the true pre-charge pack voltage rather than the live
            // USB rail.
            println!("battery held raw : {}", format_battery_held_raw_mv(&s));
        }

        Cmd::Identity {
            name,
            set_name,
            raw,
        } => {
            // SET (optional): persist a new device display name to the
            // identity store before reading it back. Additive to the
            // pre-existing read-only behavior below — with `set_name` absent
            // (the common case), nothing here runs and the read/QR output is
            // unchanged from before this command existed. In `--raw` mode
            // the confirmation is routed to stderr rather than stdout, so a
            // `--raw --set-name` invocation still pipes cleanly.
            if let Some(new_name) = &set_name {
                if new_name.len() > protocol::provisioning::MAX_NAME_LEN {
                    anyhow::bail!(
                        "device name must be at most {} bytes (UTF-8); got {} bytes",
                        protocol::provisioning::MAX_NAME_LEN,
                        new_name.len()
                    );
                }
                session.set_device_name(new_name.as_bytes())?;
                let msg = if new_name.is_empty() {
                    "device name cleared".to_string()
                } else {
                    format!("device name set: \"{}\"", new_name)
                };
                if raw {
                    eprintln!("{}", msg);
                } else {
                    println!("{}", msg);
                }
            }

            let s = session.query_status()?;
            let pubkey_hex = hex::encode(s.pubkey);
            if !raw {
                println!("pubkey   : {}", pubkey_hex);
                println!(
                    "pub_hash : 0x{:02X}  (routing hash = pubkey[0])",
                    s.pubkey[0]
                );
                println!(
                    "name     : {}",
                    session.last_device_name().unwrap_or("(unnamed)")
                );
            }

            // Format A: the MeshCore companion contact-add URI, built locally
            // from the identity readout above.
            // Format (meshcore-dev/MeshCore docs/faq.md §7.5, companion-v1.16.0):
            //   meshcore://contact/add?name=<name>&public_key=<hex>&type=<type>
            //   type: chat=1, repeater=2, room=3, sensor=4 — MeshCadet is a chat node.
            //
            // `--name` overrides the URI label for this invocation only; absent
            // that, the persisted device name (just set above, or read from
            // NVS) is used; absent that too, fall back to the pub_hash label —
            // this is the pre-existing default, unchanged.
            let node_name = name
                .or_else(|| session.last_device_name().map(str::to_string))
                .unwrap_or_else(|| format!("MeshCadet-{:02X}", s.pubkey[0]));
            let uri = build_contact_add_uri(&node_name, &pubkey_hex);

            if !raw {
                println!("\nMeshCore contact URI (chat node):\n{}\n", uri);

                // Render the URI as a terminal QR code.  Dense1x2 packs two QR rows
                // per text line (Unicode half-blocks) so the code stays compact and
                // square in a normal terminal; the quiet zone is required for
                // reliable scanning.
                match qrcode::QrCode::new(uri.as_bytes()) {
                    Ok(code) => {
                        let rendered = code
                            .render::<qrcode::render::unicode::Dense1x2>()
                            .quiet_zone(true)
                            .build();
                        println!("{}", rendered);
                        println!(
                            "Scan with a MeshCore companion app to add this node as a contact."
                        );
                    }
                    Err(e) => {
                        eprintln!(
                            "warning: could not render QR code ({}); use the URI above.",
                            e
                        );
                    }
                }
            }

            // Format B: the device's own signed self-advert "card", fetched
            // fresh over serial — the host cannot synthesize this (the
            // signature needs the device's Ed25519 private key, which never
            // leaves it). This is the format `meshcore-cli import_contact`
            // expects.
            //
            // In `--raw` mode this is the command's ENTIRE job, so a failure
            // here (e.g. older firmware that predates `FRAME_QUERY_ADVERT`)
            // propagates and the command exits non-zero — there is nothing
            // sensible to print instead. In normal mode Format A above has
            // already fully succeeded and been printed; treat a Format B
            // fetch failure as non-fatal (mirrors the QR-render-failure
            // fallback above) so `identity` degrades to "Format A only"
            // rather than losing output the user already had before this
            // command grew a second, independent device round-trip.
            match session.query_advert() {
                Ok(card) => {
                    let mut uri_buf = [0u8; protocol::MAX_CARD_URI_LEN];
                    let n = protocol::card_to_uri(&card, &mut uri_buf);
                    let card_uri = std::str::from_utf8(&uri_buf[..n]).expect(
                        "card_to_uri always emits ASCII (meshcore:// scheme + lowercase hex)",
                    );
                    if raw {
                        // Bare URI only — no label, no trailing prose — so
                        // this is safe to capture verbatim, e.g.
                        // `meshcore-cli import_contact "$(meshcadet ... identity --raw)"`.
                        println!("{}", card_uri);
                    } else {
                        println!(
                            "Card URI (paste verbatim into `meshcore-cli import_contact <URI>`):\n{}",
                            card_uri
                        );
                    }
                }
                Err(e) if raw => return Err(e),
                Err(e) => {
                    eprintln!(
                        "warning: could not fetch the device's self-advert card ({}); \
                         Format A above is still valid, but Format B is unavailable this run \
                         (older firmware without FRAME_QUERY_ADVERT support, or a transient \
                         serial error).",
                        e
                    );
                }
            }
        }

        Cmd::ListContacts => {
            let contacts = session.list_contacts()?;
            if contacts.is_empty() {
                println!("no contacts configured");
            } else {
                println!("idx\tpubkey                                                           \ttelemetry\tname");
                for c in &contacts {
                    let name = std::str::from_utf8(&c.display_name[..c.display_name_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    println!(
                        "{}\t{}\t{}\t{}",
                        c.index,
                        hex::encode(c.pubkey),
                        c.telemetry_enable,
                        name,
                    );
                }
                println!("{} contact(s)", contacts.len());
            }
        }

        Cmd::ListChannels => {
            let channels = session.list_channels()?;
            if channels.is_empty() {
                println!("no channels configured");
            } else {
                println!("idx\thash\tbits\tprimary\tname");
                for ch in &channels {
                    let name = std::str::from_utf8(&ch.name[..ch.name_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    println!(
                        "{}\t0x{:02X}\t{}\t{}\t{}",
                        ch.index,
                        ch.channel_hash,
                        ch.key_len as u32 * 8,
                        ch.primary,
                        name,
                    );
                }
                println!("{} channel(s)", channels.len());
            }
        }

        Cmd::AddContact {
            pubkey,
            name,
            telemetry,
        } => {
            let pk = parse_32bytes_hex(&pubkey, "pubkey")?;
            let name_bytes = name.as_deref().unwrap_or("").as_bytes().to_vec();
            session.add_contact(&pk, telemetry, &name_bytes)?;
            println!(
                "contact added: {} (telemetry={}{})",
                hex_short(&pk),
                telemetry,
                name.map(|n| format!(", name=\"{}\"", n))
                    .unwrap_or_default()
            );
            // The on-air dispatcher's allowlist + telemetry gate is a boot-time
            // snapshot of the provisioned config (see firmware/src/main.rs). A
            // runtime edit persists to flash and shows up in `list-contacts`
            // immediately, but does NOT change the running radio path until the
            // device reboots. Make that explicit so an enabled-telemetry contact
            // is not silently dropped on air despite list-contacts showing it.
            println!(
                "  note: reboot the device to apply this new contact to the live mesh (the allowlist is loaded at boot); use update-contact to edit an existing contact in place."
            );
        }

        Cmd::DelContact { pubkey } => {
            let pk = parse_32bytes_hex(&pubkey, "pubkey")?;
            session.del_contact(&pk)?;
            println!("contact removed: {}", hex_short(&pk));
        }

        Cmd::UpdateContact {
            pubkey,
            name,
            telemetry,
            no_telemetry,
        } => {
            let pk = parse_32bytes_hex(&pubkey, "pubkey")?;
            let telemetry_update = match (telemetry, no_telemetry) {
                (true, false) => Some(true),
                (false, true) => Some(false),
                (false, false) => None,
                (true, true) => unreachable!("clap rejects --telemetry with --no-telemetry"),
            };
            if name.is_none() && telemetry_update.is_none() {
                anyhow::bail!("specify at least one of --name, --telemetry, --no-telemetry");
            }
            let name_bytes = match &name {
                Some(n) => Some(contact_name_bytes(n)?),
                None => None,
            };
            session.update_contact(&pk, telemetry_update, name_bytes.as_deref())?;
            let mut changes: Vec<String> = Vec::new();
            if let Some(t) = telemetry_update {
                changes.push(format!("telemetry={}", t));
            }
            if let Some(n) = &name {
                if n.is_empty() {
                    changes.push("name cleared".to_string());
                } else {
                    changes.push(format!("name=\"{}\"", n));
                }
            }
            println!(
                "contact updated: {} ({})",
                hex_short(&pk),
                changes.join(", ")
            );
            if telemetry_update.is_some() {
                println!("  telemetry gate updated live (no reboot required).");
            }
            if name.is_some() {
                println!(
                    "  note: reboot the device to refresh the on-device contact list with the new name."
                );
            }
        }

        Cmd::AddChannel {
            secret,
            secret_file,
            secret_env,
            secret_stdin,
            name,
            primary,
            share_uri,
        } => {
            let secret = resolve_channel_secret(
                secret.as_deref(),
                secret_file.as_deref(),
                secret_env.as_deref(),
                secret_stdin,
            )?;
            let (sec, key_len) = parse_channel_secret_hex(&secret)?;
            // Refuse an over-long name rather than let the wire encoder
            // silently truncate it (ADR-0019 §D9 X-1). This runs BEFORE the
            // write, so a refused invocation has no side effects.
            let name_bytes = channel_name_bytes(name.as_deref())?;
            session.add_channel(&sec, key_len, primary, &name_bytes)?;
            println!(
                "channel added: hash=0x{:02X} ({}bit, primary={}{})",
                protocol::channel_hash_var(&sec[..key_len as usize]),
                key_len as u32 * 8,
                primary,
                name.as_deref()
                    .map(|n| format!(", name=\"{}\"", n))
                    .unwrap_or_default()
            );
            if share_uri {
                // Canonical lowercase hex of the SIGNIFICANT bytes: 32 hex
                // chars (128-bit) or 64 (256-bit), which is exactly the
                // format `parse_channel_uri`/`validateChannelSecretHex`
                // accept. The secret is the artifact, so this is an opt-in
                // stdout surface like `add-room`'s URI, never a list column.
                let secret_hex = hex::encode(&sec[..key_len as usize]);
                let uri = build_channel_uri(name.as_deref().unwrap_or(""), &secret_hex);
                println!("\nMeshCadet channel share URI:\n{}\n", uri);
                println!(
                    "This URI contains the channel secret — anyone who has it can read and write \
                     this channel. It is a meshcadet:// URI, not a MeshCore contact/add URI; give \
                     it only to the device(s) that should join."
                );
            }
        }

        Cmd::DelChannel {
            secret,
            secret_file,
            secret_env,
            secret_stdin,
        } => {
            let secret = resolve_channel_secret(
                secret.as_deref(),
                secret_file.as_deref(),
                secret_env.as_deref(),
                secret_stdin,
            )?;
            let (sec, key_len) = parse_channel_secret_hex(&secret)?;
            session.del_channel(&sec)?;
            println!(
                "channel removed: hash=0x{:02X}",
                protocol::channel_hash_var(&sec[..key_len as usize])
            );
        }

        Cmd::UpdateChannel {
            secret,
            secret_file,
            secret_env,
            secret_stdin,
            name,
        } => {
            let secret = resolve_channel_secret(
                secret.as_deref(),
                secret_file.as_deref(),
                secret_env.as_deref(),
                secret_stdin,
            )?;
            let (sec, key_len) = parse_channel_secret_hex(&secret)?;
            let name_bytes = channel_name_bytes(Some(&name))?;
            session.update_channel(&sec, &name_bytes)?;
            println!(
                "channel updated: hash=0x{:02X} ({})",
                protocol::channel_hash_var(&sec[..key_len as usize]),
                if name.is_empty() {
                    "name cleared".to_string()
                } else {
                    format!("name=\"{}\"", name)
                }
            );
            println!(
                "  note: reboot the device to refresh the on-device channel list with the new name."
            );
        }

        Cmd::GenChannelSecret { .. } => {
            unreachable!("handled above, before the device transport is opened")
        }

        Cmd::ListRooms => {
            let rooms = session.list_rooms()?;
            if rooms.is_empty() {
                println!("no rooms configured");
            } else {
                println!("idx\tpubkey                                                           \tsync_since\tperms\tname");
                for r in &rooms {
                    let name = std::str::from_utf8(&r.name[..r.name_len as usize])
                        .unwrap_or("<invalid utf-8>");
                    println!(
                        "{}\t{}\t{}\t0x{:02X}\t{}",
                        r.index,
                        hex::encode(r.pubkey),
                        r.sync_since,
                        r.permissions,
                        name,
                    );
                }
                println!("{} room(s)", rooms.len());
            }
        }

        Cmd::AddRoom {
            pubkey,
            name,
            password,
            password_file,
            password_env,
            password_stdin,
        } => {
            let pk = parse_32bytes_hex(&pubkey, "pubkey")?;
            let guest_password = resolve_guest_password(
                password.as_deref(),
                password_file.as_deref(),
                password_env.as_deref(),
                password_stdin,
            )?;
            // Warn (length only — never the value) if the device will
            // silently truncate the password, rather than let a mismatch
            // surface later as an inexplicable login failure.
            if let Some(warning) = password_truncation_warning(guest_password.len()) {
                eprintln!("{warning}");
            }
            let name_bytes = name.as_deref().unwrap_or("").as_bytes().to_vec();
            session.add_room(&pk, guest_password.as_bytes(), &name_bytes)?;
            println!(
                "room added: {}{}",
                hex_short(&pk),
                name.as_deref()
                    .map(|n| format!(", name=\"{}\"", n))
                    .unwrap_or_default()
            );
            // Same boot-time gate as add-contact: the live allowlist is
            // populated from the provisioned contact list at boot (see
            // firmware-core's `config_store` module docs), and a room is a
            // contact under the hood.
            println!(
                "  note: reboot the device to apply this to the live mesh (allowlist is loaded at boot)."
            );

            let display_name = name.unwrap_or_else(|| format!("Room-{:02X}", pk[0]));
            let uri = build_room_add_uri(&display_name, &hex::encode(pk));
            println!("\nMeshCore room URI:\n{}\n", uri);
            match qrcode::QrCode::new(uri.as_bytes()) {
                Ok(code) => {
                    let rendered = code
                        .render::<qrcode::render::unicode::Dense1x2>()
                        .quiet_zone(true)
                        .build();
                    println!("{}", rendered);
                    println!(
                        "Scan with a MeshCore companion app to add this room as a contact. \
                         The guest password is NOT encoded in this QR (see ADR-0002 §7) — \
                         communicate it separately."
                    );
                }
                Err(e) => {
                    eprintln!(
                        "warning: could not render QR code ({}); use the URI above.",
                        e
                    );
                }
            }
        }

        Cmd::DelRoom { pubkey } => {
            let pk = parse_32bytes_hex(&pubkey, "pubkey")?;
            session.del_room(&pk)?;
            println!("room removed: {}", hex_short(&pk));
            // FINDING E (deep-review pass 2, meshcadet-room-lifecycle-session-store):
            // unlike a deleted plain contact/channel, a room server has an
            // ACTIVE dispatcher-loop session (`RoomRuntime` in firmware's
            // main.rs) that this edit does not touch — see admin_server.rs's
            // FRAME_DEL_ROOM handler doc. Until the device reboots it keeps
            // logging in to, keep-aliving, and syncing from this room exactly
            // as before, so the operator must not be left assuming the device
            // stopped talking to it the moment this command returns.
            println!(
                "  note: reboot the device to stop it logging in to / syncing from this room \
                 (the live session keeps running until then)."
            );
        }

        Cmd::UpdateRoom { pubkey, name } => {
            let pk = parse_32bytes_hex(&pubkey, "pubkey")?;
            let name_bytes = room_name_bytes(&name)?;
            session.update_room(&pk, &name_bytes)?;
            println!(
                "room updated: {} ({})",
                hex_short(&pk),
                if name.is_empty() {
                    "name cleared".to_string()
                } else {
                    format!("name=\"{}\"", name)
                }
            );
            println!(
                "  note: reboot the device to refresh the on-device room label with the new name."
            );
        }

        Cmd::SetNotifDefaults { visual, audible } => {
            session.set_notif_defaults(visual, audible)?;
            println!(
                "notification defaults set: visual={}, audible={}",
                visual, audible
            );
        }

        Cmd::SetRegion { name, clear } => {
            if clear {
                session.set_region(b"")?;
                println!("region cleared — device will emit plain unscoped flood frames");
            } else {
                let name = name.context("specify --name <region> or --clear")?;
                if let Err(err) = protocol::region::validate_region_name(name.as_bytes()) {
                    anyhow::bail!(
                        "invalid region name {:?}: {:?} (1-{} bytes; allowed: '-', '$', '#', digits, 'A' and above; leading '$' private regions are unsupported)",
                        name,
                        err,
                        protocol::region::REGION_NAME_MAX
                    );
                }
                session.set_region(name.as_bytes())?;
                println!("region set: {:?} — commit provisioning to persist it", name);
            }
        }

        Cmd::SetPin {
            pin,
            pin_file,
            pin_env,
            pin_stdin,
        } => {
            let pin = resolve_admin_pin(
                pin.as_deref(),
                pin_file.as_deref(),
                pin_env.as_deref(),
                pin_stdin,
                "admin PIN (leave empty for none)",
            )?;
            session.set_pin(pin.as_bytes())?;
            println!("PIN set successfully");
        }

        Cmd::Commit => {
            session.commit()?;
            println!("provisioning committed — config persisted to flash");
        }

        Cmd::ResetPin {
            pin,
            pin_file,
            pin_env,
            pin_stdin,
        } => {
            let pin = resolve_admin_pin(
                pin.as_deref(),
                pin_file.as_deref(),
                pin_env.as_deref(),
                pin_stdin,
                "admin PIN (leave empty for none)",
            )?;
            session.set_pin(pin.as_bytes())?;
            println!("PIN reset successfully (physical possession authenticated)");
        }

        Cmd::SetLockPin {
            pin,
            pin_file,
            pin_env,
            pin_stdin,
        } => {
            let pin = resolve_admin_pin(
                pin.as_deref(),
                pin_file.as_deref(),
                pin_env.as_deref(),
                pin_stdin,
                "lock PIN (exactly 4 digits)",
            )?;
            let pin = validate_lock_pin(&pin)?;
            session.set_lock_pin(&pin)?;
            println!("lock PIN set successfully");
        }

        Cmd::ResetLockPin {
            pin,
            pin_file,
            pin_env,
            pin_stdin,
        } => {
            let pin = resolve_admin_pin(
                pin.as_deref(),
                pin_file.as_deref(),
                pin_env.as_deref(),
                pin_stdin,
                "lock PIN (exactly 4 digits)",
            )?;
            let pin = validate_lock_pin(&pin)?;
            session.set_lock_pin(&pin)?;
            println!("lock PIN reset successfully (physical possession authenticated)");
        }

        Cmd::LockConfig {
            enable,
            disable,
            timeout,
        } => {
            if !enable && !disable {
                anyhow::bail!("specify exactly one of --enable, --disable");
            }
            let (lock_flags, lock_timeout_s) = if enable {
                let timeout = timeout.context("--enable requires --timeout <seconds>")?;
                validate_lock_timeout(timeout)?;
                (protocol::provisioning::LOCK_SCREEN_ENABLE, timeout)
            } else {
                (0u8, protocol::provisioning::LOCK_TIMEOUT_DEFAULT_S)
            };
            session.set_lock_config(lock_flags, lock_timeout_s)?;
            if enable {
                println!("screen lock enabled, timeout={}s", lock_timeout_s);
            } else {
                println!("screen lock disabled");
            }
        }

        Cmd::LockStatus => {
            let s = session.query_lock()?;
            let enabled = s.lock_flags & protocol::provisioning::LOCK_SCREEN_ENABLE != 0;
            println!("enabled  : {}", enabled);
            println!("timeout  : {}s", s.lock_timeout_s);
            println!("pin set  : {}", s.pin_set);
        }

        Cmd::ExportHistory => {
            let entries = session.export_history()?;
            if entries.is_empty() {
                println!("no history entries");
            } else {
                let iw = host::history_format::idx_width(entries.len());
                println!("{}", host::history_format::history_header(iw));
                for (i, (e, is_ours)) in entries.iter().enumerate() {
                    println!(
                        "{}",
                        host::history_format::format_history_line(i, e, *is_ours, iw)
                    );
                }
            }
        }

        Cmd::ClearHistory => {
            session.clear_history()?;
            println!("history cleared — all conversations (DMs and channels) wiped on flash");
            println!("  note: reboot the device to refresh the on-screen conversation views.");
        }

        Cmd::ExportConfig { output, force } => {
            if !force && output.exists() {
                anyhow::bail!(
                    "output file already exists: {} (pass --force to overwrite)",
                    output.display()
                );
            }
            eprintln!("reading device configuration…");
            let bytes = session.export_config()?;
            let backup = firmware_core::config_backup::decode_backup(&bytes)
                .map_err(|e| anyhow::anyhow!("device exported invalid config backup: {e}"))?;
            println!("{}", host::config_backup::format_summary(&backup.summary()));
            host::config_backup::write_backup_atomically(&output, &bytes, force)?;
            println!(
                "wrote unencrypted config backup ({} bytes, mode 0600) to {}",
                bytes.len(),
                output.display()
            );
            println!(
                "  warning: this file contains channel secrets, room guest passwords, admin PIN, and lock PIN."
            );
            println!(
                "  the Ed25519 identity seed/private key and message history are NOT included."
            );
        }

        Cmd::ImportConfig { input, yes } => {
            // Validate locally (format + CRC + semantics) BEFORE any serial
            // traffic or confirmation prompt.
            let (bytes, backup) = host::config_backup::read_and_validate_backup(&input)?;
            println!("{}", host::config_backup::format_summary(&backup.summary()));
            println!(
                "warning: this backup is unencrypted and contains channel secrets, room guest passwords,"
            );
            println!(
                "         admin PIN, and lock PIN. Restoring replaces the WHOLE device config;"
            );
            println!(
                "         the device keeps its own Ed25519 identity seed and history is untouched."
            );

            let status = session.query_status()?;
            if status.pubkey != backup.source_pubkey {
                println!(
                    "warning: backup source pubkey {} differs from connected device {};",
                    hex::encode(backup.source_pubkey),
                    hex::encode(status.pubkey)
                );
                println!("         the device keeps its own identity (only config is restored).");
            }

            let stdin_is_tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
            if !yes && stdin_is_tty {
                eprint!(
                    "Type 'yes' to replace the whole device configuration (this reboots the device): "
                );
                std::io::stderr().flush().ok();
            }
            let confirmed = host::config_backup::confirm_replacement(yes, stdin_is_tty, || {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).map(|_| line)
            })?;
            if !confirmed {
                println!("import cancelled — nothing was sent.");
                return Ok(());
            }
            eprintln!(
                "importing config backup ({} bytes, {} chunk(s))…",
                bytes.len(),
                bytes
                    .len()
                    .div_ceil(protocol::provisioning::MAX_CONFIG_CHUNK_DATA_LEN)
            );
            match session.import_config(&bytes)? {
                host::session::ImportConfigOutcome::Committed => {
                    println!(
                        "config backup imported — device is rebooting to apply the restored configuration."
                    );
                }
                host::session::ImportConfigOutcome::CommittedWithDisconnect => {
                    println!(
                        "config backup committed — connection closed as the device reboots to apply it."
                    );
                }
            }
            println!(
                "  reconnect and verify with `meshcadet --port <P> status` / `export-config` once it is back up."
            );
        }
    }

    Ok(())
}

/// `gen-channel-secret` implementation: fill `bits.byte_len()` bytes from
/// `OsRng` (a CSPRNG — matches `firmware`/`protocol`'s use of the same RNG
/// for identity key material) and print them as lowercase hex, exactly the
/// format [`parse_channel_secret_hex`] expects. No device round trip.
fn gen_channel_secret(bits: SecretBits) -> anyhow::Result<()> {
    println!("{}", generate_channel_secret_hex(bits));
    Ok(())
}

/// Pure core of `gen-channel-secret`, split out from [`gen_channel_secret`]
/// so tests can exercise the actual RNG-to-hex path without capturing
/// stdout.
fn generate_channel_secret_hex(bits: SecretBits) -> String {
    use rand::RngCore;

    let byte_len = bits.byte_len();
    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf[..byte_len]);
    hex::encode(&buf[..byte_len])
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Decode a 64-char hex string into a 32-byte array.
///
/// Used for Ed25519 public keys (contacts), which are always exactly 32 bytes.
/// For channel secrets (which may be 16 or 32 bytes), use
/// [`parse_channel_secret_hex`] instead.
fn parse_32bytes_hex(s: &str, label: &str) -> anyhow::Result<[u8; 32]> {
    let bytes = hex::decode(s).map_err(|e| anyhow::anyhow!("invalid {} hex: {}", label, e))?;
    if bytes.len() != 32 {
        anyhow::bail!(
            "{} must be exactly 32 bytes (64 hex chars); got {} bytes",
            label,
            bytes.len()
        );
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

/// Parse a channel secret from hex.  Returns `(secret_bytes: [u8; 32], key_len: u8)`.
///
/// Accepts:
/// - **32 hex chars (16 bytes, 128-bit)**: bytes `[0..16]` = secret; bytes
///   `[16..32]` = zero-padded.  Returns `key_len = 16`.
/// - **64 hex chars (32 bytes, 256-bit)**: all bytes significant.  Returns
///   `key_len = 32`.
///
/// The `key_len` is forwarded to the device in the `ADD_CHANNEL` frame so the
/// firmware can compute the correct 1-byte channel hash:
/// - 128-bit: `SHA-256(secret[0..16])[0]`
/// - 256-bit: `SHA-256(secret)[0]`
fn parse_channel_secret_hex(s: &str) -> anyhow::Result<([u8; 32], u8)> {
    let bytes = hex::decode(s).map_err(|e| anyhow::anyhow!("invalid secret hex: {}", e))?;
    if let Some(warning) = weak_secret_pattern_warning(&bytes) {
        eprintln!("{}", warning);
    }
    match bytes.len() {
        16 => {
            let mut arr = [0u8; 32];
            arr[..16].copy_from_slice(&bytes);
            Ok((arr, 16))
        }
        32 => {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&bytes);
            Ok((arr, 32))
        }
        n => anyhow::bail!(
            "secret must be 16 bytes (32 hex chars, 128-bit) or 32 bytes (64 hex chars, 256-bit); got {} bytes ({})",
            n,
            s.len()
        ),
    }
}

/// Validate `add-channel`'s display name against the wire format's byte
/// budget, refusing rather than truncating.
///
/// `protocol::encode_add_channel` clamps to `MAX_NAME_LEN` (32) bytes
/// (`protocol/src/provisioning.rs:846`), and `encodeAddChannel`
/// (`site/provisioner/codec.js`) does the same — so before this check a
/// 40-byte name was accepted by the CLI, sent, and silently stored as its
/// first 32 bytes. That clamp stays in place as defence in depth; it is
/// never what decides whether the name the operator typed is the name the
/// device gets. Mirrors `Cmd::Identity`'s `set_name` check (this repo's one
/// pre-existing place that refuses instead of truncating), and the browser's
/// `validateChannelName` (`site/provisioner/validation.js`) uses the same
/// byte rule and the same error wording.
///
/// A byte length, not a character count, so a multi-byte UTF-8 name has a
/// lower character ceiling. `None`/empty is valid (channels may be unnamed).
fn channel_name_bytes(name: Option<&str>) -> anyhow::Result<Vec<u8>> {
    bounded_name_bytes(name.unwrap_or(""), "channel")
}

/// Same byte-budget validation for `update-contact`'s display name.
fn contact_name_bytes(name: &str) -> anyhow::Result<Vec<u8>> {
    bounded_name_bytes(name, "contact")
}

/// Same byte-budget validation for `update-room`'s display name.
fn room_name_bytes(name: &str) -> anyhow::Result<Vec<u8>> {
    bounded_name_bytes(name, "room")
}

/// Refuse an over-length UTF-8 name rather than letting a wire encoder
/// truncate it silently. The byte limit is [`protocol::provisioning::MAX_NAME_LEN`].
fn bounded_name_bytes(name: &str, label: &str) -> anyhow::Result<Vec<u8>> {
    let bytes = name.as_bytes();
    if bytes.len() > protocol::provisioning::MAX_NAME_LEN {
        anyhow::bail!(
            "{} name must be at most {} bytes (UTF-8); got {} bytes",
            label,
            protocol::provisioning::MAX_NAME_LEN,
            bytes.len()
        );
    }
    Ok(bytes.to_vec())
}

/// Floor-raiser for [`parse_channel_secret_hex`]: flags obviously
/// low-entropy secret bytes with a stderr warning.
///
/// Deliberately a *floor*, not an entropy estimator: it only catches the
/// patterns a hand-typed placeholder is likely to be (all-zero, all one
/// repeated byte, a simple ascending/descending byte run like
/// `000102030405…` or `ffedcba9…`). It never rejects — any real CSPRNG
/// output, including one that coincidentally resembles a pattern in a tiny
/// slice, still parses and provisions; this is a warning surface for the
/// "operator hand-typed 32 zeroes" case the audit flagged, not a gate.
fn weak_secret_pattern_warning(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 2 {
        return None;
    }
    const ADVICE: &str =
        "generate a real one with `meshcadet gen-channel-secret --bits 128` (or `--bits 256`).";
    if bytes.iter().all(|&b| b == bytes[0]) {
        return Some(format!(
            "warning: secret is {} repeated 0x{:02x} bytes — this has near-zero entropy; {ADVICE}",
            bytes.len(),
            bytes[0],
        ));
    }
    let ascending = bytes.windows(2).all(|w| w[1] == w[0].wrapping_add(1));
    let descending = bytes.windows(2).all(|w| w[1] == w[0].wrapping_sub(1));
    if ascending || descending {
        return Some(format!(
            "warning: secret is a simple sequential byte pattern — this has near-zero entropy; {ADVICE}"
        ));
    }
    None
}

/// First 4 bytes of a 32-byte value as `aabbccdd…` shorthand for display.
fn hex_short(b: &[u8; 32]) -> String {
    format!("{}…", hex::encode(&b[..4]))
}

/// Resolve `add-room`'s guest password from exactly one of its four
/// mutually-exclusive sources, or prompt for it interactively if none were
/// given.
///
/// Precedence is irrelevant by construction — at most one of `password`,
/// `password_file`, `password_env`, `password_stdin` may be set; more than
/// one is a user error, rejected up front. Never logs, echoes, or embeds the
/// resolved password in an error message (a file-read or env-lookup error
/// names the *path*/*variable*, never the secret).
fn resolve_guest_password(
    password: Option<&str>,
    password_file: Option<&std::path::Path>,
    password_env: Option<&str>,
    password_stdin: bool,
) -> anyhow::Result<String> {
    let sources_given = password.is_some() as u8
        + password_file.is_some() as u8
        + password_env.is_some() as u8
        + password_stdin as u8;
    if sources_given > 1 {
        anyhow::bail!(
            "specify at most one of --password, --password-file, --password-env, --password-stdin"
        );
    }

    if let Some(p) = password {
        return Ok(p.to_string());
    }
    if let Some(path) = password_file {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading --password-file {}", path.display()))?;
        return Ok(raw.trim_end_matches(['\r', '\n']).to_string());
    }
    if let Some(var) = password_env {
        let raw = std::env::var(var)
            .map_err(|_| anyhow::anyhow!("environment variable {var} is not set"))?;
        return Ok(raw);
    }
    if password_stdin {
        let mut raw = String::new();
        std::io::stdin()
            .read_line(&mut raw)
            .context("reading guest password from stdin")?;
        return Ok(raw.trim_end_matches(['\r', '\n']).to_string());
    }

    // No source given: prompt interactively on stderr (so `--raw`-style
    // piping of stdout is never polluted). MeshCadet carries no
    // hidden-input dependency today, so this echoes to the terminal like
    // any other `read_line` prompt — still strictly better than
    // `--password` landing in shell history.
    eprint!("guest password (leave empty for none): ");
    std::io::stderr().flush().ok();
    let mut raw = String::new();
    std::io::stdin()
        .read_line(&mut raw)
        .context("reading guest password from stdin prompt")?;
    Ok(raw.trim_end_matches(['\r', '\n']).to_string())
}

/// Resolve `add-channel`/`del-channel`'s channel secret from exactly one of
/// its four mutually-exclusive sources, or prompt for it interactively if
/// none were given. Mirrors [`resolve_guest_password`].
///
/// Precedence is irrelevant by construction — at most one of `secret`,
/// `secret_file`, `secret_env`, `secret_stdin` may be set; more than one is
/// a user error, rejected up front. Never logs, echoes, or embeds the
/// resolved secret in an error message (a file-read or env-lookup error
/// names the *path*/*variable*, never the secret).
///
/// Only trailing `\r`/`\n` are stripped, never trimmed further —
/// `del-channel --secret` must match EXACTLY what was passed to
/// `add-channel`, and any additional trimming here (or divergent trimming
/// between the file/env/stdin branches) would open a mismatch between the
/// two commands' resolved values.
fn resolve_channel_secret(
    secret: Option<&str>,
    secret_file: Option<&std::path::Path>,
    secret_env: Option<&str>,
    secret_stdin: bool,
) -> anyhow::Result<String> {
    let sources_given = secret.is_some() as u8
        + secret_file.is_some() as u8
        + secret_env.is_some() as u8
        + secret_stdin as u8;
    if sources_given > 1 {
        anyhow::bail!(
            "specify at most one of --secret, --secret-file, --secret-env, --secret-stdin"
        );
    }

    if let Some(s) = secret {
        return Ok(s.to_string());
    }
    if let Some(path) = secret_file {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading --secret-file {}", path.display()))?;
        return Ok(raw.trim_end_matches(['\r', '\n']).to_string());
    }
    if let Some(var) = secret_env {
        let raw = std::env::var(var)
            .map_err(|_| anyhow::anyhow!("environment variable {var} is not set"))?;
        return Ok(raw);
    }
    if secret_stdin {
        let mut raw = String::new();
        std::io::stdin()
            .read_line(&mut raw)
            .context("reading channel secret from stdin")?;
        return Ok(raw.trim_end_matches(['\r', '\n']).to_string());
    }

    // No source given: prompt interactively on stderr (so `--raw`-style
    // piping of stdout is never polluted) — mirrors resolve_guest_password.
    eprint!("channel secret (hex): ");
    std::io::stderr().flush().ok();
    let mut raw = String::new();
    std::io::stdin()
        .read_line(&mut raw)
        .context("reading channel secret from stdin prompt")?;
    Ok(raw.trim_end_matches(['\r', '\n']).to_string())
}

/// Resolve `set-pin`/`reset-pin`'s admin PIN from exactly one of its four
/// mutually-exclusive sources, or prompt for it interactively if none were
/// given. Mirrors [`resolve_guest_password`]/[`resolve_channel_secret`].
///
/// Also reused, unchanged in its four-source resolution logic, by
/// `set-lock-pin`/`reset-lock-pin` for the **screen-lock** PIN — a distinct
/// secret from the admin PIN, validated separately by
/// [`validate_lock_pin`]. `prompt_label` is the only thing that varies
/// between the two callers: it names which PIN is being asked for on the
/// interactive-prompt fallback, so a `set-lock-pin` run with no `--pin*`
/// source given does not confusingly ask for "admin PIN".
///
/// Precedence is irrelevant by construction — at most one of `pin`,
/// `pin_file`, `pin_env`, `pin_stdin` may be set; more than one is a user
/// error, rejected up front. Never logs, echoes, or embeds the resolved PIN
/// in an error message (a file-read or env-lookup error names the
/// *path*/*variable*, never the PIN).
fn resolve_admin_pin(
    pin: Option<&str>,
    pin_file: Option<&std::path::Path>,
    pin_env: Option<&str>,
    pin_stdin: bool,
    prompt_label: &str,
) -> anyhow::Result<String> {
    let sources_given =
        pin.is_some() as u8 + pin_file.is_some() as u8 + pin_env.is_some() as u8 + pin_stdin as u8;
    if sources_given > 1 {
        anyhow::bail!("specify at most one of --pin, --pin-file, --pin-env, --pin-stdin");
    }

    if let Some(p) = pin {
        return Ok(p.to_string());
    }
    if let Some(path) = pin_file {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading --pin-file {}", path.display()))?;
        return Ok(raw.trim_end_matches(['\r', '\n']).to_string());
    }
    if let Some(var) = pin_env {
        let raw = std::env::var(var)
            .map_err(|_| anyhow::anyhow!("environment variable {var} is not set"))?;
        return Ok(raw);
    }
    if pin_stdin {
        let mut raw = String::new();
        std::io::stdin()
            .read_line(&mut raw)
            .context("reading admin PIN from stdin")?;
        return Ok(raw.trim_end_matches(['\r', '\n']).to_string());
    }

    // No source given: prompt interactively on stderr — mirrors
    // resolve_guest_password.
    eprint!("{prompt_label}: ");
    std::io::stderr().flush().ok();
    let mut raw = String::new();
    std::io::stdin()
        .read_line(&mut raw)
        .context("reading admin PIN from stdin prompt")?;
    Ok(raw.trim_end_matches(['\r', '\n']).to_string())
}

/// Validate a screen-lock PIN host-side: exactly
/// [`protocol::provisioning::LOCK_PIN_LEN`] ASCII digits — refuse anything
/// else here, before any byte reaches the port. This is **in addition to**,
/// never a substitute for, `decode_set_lock_pin`'s own device-side/decode-path
/// rejection (`ProvError::LockPinInvalid`) — a bad host-side check here would
/// leave the wire-level guarantee as the only protection.
///
/// The error message never echoes the PIN — only its byte length.
fn validate_lock_pin(pin: &str) -> anyhow::Result<[u8; protocol::provisioning::LOCK_PIN_LEN]> {
    let bytes = pin.as_bytes();
    if bytes.len() != protocol::provisioning::LOCK_PIN_LEN || !bytes.iter().all(u8::is_ascii_digit)
    {
        anyhow::bail!(
            "lock PIN must be exactly {} ASCII digits (got {} bytes)",
            protocol::provisioning::LOCK_PIN_LEN,
            bytes.len(),
        );
    }
    let mut out = [0u8; protocol::provisioning::LOCK_PIN_LEN];
    out.copy_from_slice(bytes);
    Ok(out)
}

/// Validate a `lock-config --enable --timeout <seconds>` value host-side:
/// must fall in `LOCK_TIMEOUT_MIN_S..=LOCK_TIMEOUT_MAX_S`. Refused here, with
/// the bound named, rather than silently clamped — the decode path itself
/// does not clamp either (see `SetLockConfigPayload::lock_timeout_s`'s doc
/// comment), so a host-side clamp would just move the "what value actually
/// landed" surprise from the wire to the CLI instead of removing it.
fn validate_lock_timeout(timeout: u16) -> anyhow::Result<()> {
    let min = protocol::provisioning::LOCK_TIMEOUT_MIN_S;
    let max = protocol::provisioning::LOCK_TIMEOUT_MAX_S;
    if !(min..=max).contains(&timeout) {
        anyhow::bail!(
            "--timeout must be in {}..={} seconds (got {})",
            min,
            max,
            timeout
        );
    }
    Ok(())
}

/// Build the "your guest password will be truncated" warning for `add-room`,
/// or `None` if `password_len` fits under the device's limit. Reports only
/// the byte counts — never the password itself — so the caller can print it
/// straight to stderr without risking a leak.
///
/// The wire limit is `MAX_ROOM_PASSWORD_LEN` bytes INCLUDING the NUL
/// terminator `encode_anon_req_login` always appends (see that fn's doc) —
/// only `MAX_ROOM_PASSWORD_LEN - 1` password bytes ever reach the wire.
/// Warning at `password_len > MAX_ROOM_PASSWORD_LEN` (the old boundary) let a
/// password of exactly `MAX_ROOM_PASSWORD_LEN` bytes provision with no
/// warning at all, while silently operating as only its first
/// `MAX_ROOM_PASSWORD_LEN - 1` characters.
fn password_truncation_warning(password_len: usize) -> Option<String> {
    let effective_limit = protocol::provisioning::MAX_ROOM_PASSWORD_LEN - 1;
    if password_len > effective_limit {
        Some(format!(
            "warning: guest password is {password_len} bytes; the device only uses the first \
             {effective_limit} and will truncate it."
        ))
    } else {
        None
    }
}

/// Build the MeshCore companion contact-add URI ("Format A") from a display
/// name and a hex-encoded pubkey.
///
/// `meshcore://contact/add?name=<name>&public_key=<hex>&type=<type>`
/// (meshcore-dev/MeshCore docs/faq.md §7.5, companion-v1.16.0). `type=1`
/// (chat) is hardcoded — MeshCadet is always a chat node.
///
/// Extracted verbatim from the pre-existing inline `format!` call so its
/// byte output is unchanged; see `identity_uri_format_is_byte_identical_to_pre_mission`.
fn build_contact_add_uri(name: &str, pubkey_hex: &str) -> String {
    format!(
        "meshcore://contact/add?name={}&public_key={}&type=1",
        url_encode(name),
        pubkey_hex,
    )
}

/// Room node type (`ROLE_ROOM` in `firmware_core::config_store`) as it
/// appears in a `meshcore://contact/add?...&type=<n>` URI's `type` field.
/// (Chat's `type=1` stays a literal in [`build_contact_add_uri`] — see that
/// function's regression-anchor comment.)
const URI_NODE_TYPE_ROOM: u8 = 3;

/// Build the MeshCore companion room-add URI from a display name and a
/// hex-encoded room-server pubkey.
///
/// `meshcore://contact/add?name=<name>&public_key=<hex>&type=3`
///
/// Byte-identical in shape to [`build_contact_add_uri`] except `type=3`
/// (room server) instead of `type=1` (chat) — no other parameter is added.
///
/// # Why no guest-password parameter (ADR-0002 §7)
///
/// The upstream `meshcore://contact/add` scheme (docs/faq.md §7.5) has no
/// slot for a password at ANY `type=` value — a room server is provisioned
/// there exactly like a chat contact, identity-only. A public source for the
/// companion app's query-string parser could not be located to empirically
/// verify whether it ignores or hard-fails on an unrecognized parameter (see
/// ADR-0002 §7's investigation notes), so extending this URI with a
/// non-standard `password=` param was rejected as an unverifiable
/// compatibility risk. Reusing the upstream `type=3` value AS-IS costs
/// nothing and guarantees this URI parses on every companion-app version,
/// present and future, exactly as a chat contact URI does. The guest
/// password is instead communicated out-of-band (spoken, written down,
/// printed by the host CLI alongside — not inside — the QR) and entered by
/// whatever later UI implements the actual room-login flow (out of scope
/// here).
///
/// Called by `add-room` to print the room's contact-add URI/QR alongside the
/// provisioning round trip; see [`Cmd::AddRoom`].
fn build_room_add_uri(name: &str, pubkey_hex: &str) -> String {
    format!(
        "meshcore://contact/add?name={}&public_key={}&type={}",
        url_encode(name),
        pubkey_hex,
        URI_NODE_TYPE_ROOM,
    )
}

/// Build the MeshCadet channel share URI from a display name and a
/// hex-encoded secret.
///
/// `meshcadet://channel/add?name=<pct-encoded>&secret=<32-or-64-lowercase-hex>`
///
/// Mirrors [`build_room_add_uri`]'s shape: same argument order (name first),
/// the same [`url_encode`] for the name, and the same plain concatenation.
/// Three deliberate differences from the MeshCore URI, all ADR-0019 §D9b:
///
/// - **Scheme.** `meshcadet://`, not `meshcore://` — a MeshCore companion must
///   ignore the unknown scheme rather than parse a MeshCadet channel invite as
///   one of its own `contact/add` URIs (which is why [`parse_contact_uri`]
///   stays untouched).
/// - **A `secret` parameter exists.** A channel secret is the membership token
///   itself (128/256 bits, unspeakable); unlike a room guest password it has
///   no out-of-band channel that is not the same artifact.
/// - **No `bits` and no `primary`/`default`.** The hex length already encodes
///   128 vs 256 bit, and the default channel is each device's local policy —
///   a share URI must not silently re-point the recipient's default.
///
/// The secret is lowercased here so the printed URI is the format both
/// consumers require (`parse_channel_uri` below and `validateChannelSecretHex`
/// in the browser); it is still the same key, just canonicalized.
fn build_channel_uri(name: &str, secret_hex: &str) -> String {
    format!(
        "meshcadet://channel/add?name={}&secret={}",
        url_encode(name),
        secret_hex.to_ascii_lowercase(),
    )
}

/// A decoded `meshcadet://channel/add` URI — the round-trip counterpart to
/// [`build_channel_uri`].
#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
struct ParsedChannelUri {
    name: String,
    secret_hex: String,
}

/// Parse a `meshcadet://channel/add?name=...&secret=...` URI.
///
/// Query parameters may appear in any order; an unrecognized parameter is
/// silently ignored rather than erroring (the same tolerance policy
/// [`parse_contact_uri`] applies). Unlike a room URI this parser REFUSES,
/// never normalizes: the secret must be lowercase hex of exactly 32 or 64
/// characters. Uppercase is rejected because the format is stated as
/// lowercase — accepting both would make one channel shareable in two
/// byte-different strings.
///
/// Not wired to a user-facing host command in this ADR; the browser side
/// (`site/provisioner/channel-uri.js`) has the matching parser, and both are
/// covered by round-trip tests.
#[allow(dead_code)]
fn parse_channel_uri(uri: &str) -> anyhow::Result<ParsedChannelUri> {
    let rest = uri
        .strip_prefix("meshcadet://channel/add?")
        .ok_or_else(|| anyhow::anyhow!("not a meshcadet://channel/add URI: {uri}"))?;

    let mut name = None;
    let mut secret_hex = None;
    for pair in rest.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("malformed query parameter: {pair}"))?;
        match key {
            "name" => name = Some(url_decode(value)?),
            "secret" => secret_hex = Some(value.to_string()),
            _ => {} // unrecognized parameter — ignored, not an error
        }
    }
    let name = name.ok_or_else(|| anyhow::anyhow!("missing name parameter"))?;
    let secret_hex = secret_hex.ok_or_else(|| anyhow::anyhow!("missing secret parameter"))?;
    if !secret_hex
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        anyhow::bail!(
            "secret must be lowercase hex characters only (0-9, a-f); got {secret_hex:?}"
        );
    }
    if secret_hex.len() != 32 && secret_hex.len() != 64 {
        anyhow::bail!(
            "secret must be 32 hex characters (128-bit) or 64 hex characters (256-bit); got {}",
            secret_hex.len()
        );
    }
    Ok(ParsedChannelUri { name, secret_hex })
}

/// Percent-encode a string for use as a URI query-component value (RFC 3986).
///
/// Leaves the "unreserved" set (`A-Z a-z 0-9 - _ . ~`) intact and percent-encodes
/// every other byte (spaces, `&`, `=`, `#`, UTF-8 multibyte, …) so a contact
/// display name with arbitrary characters round-trips through the MeshCore
/// companion QR scanner without breaking the URI grammar.
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{:02X}", b));
            }
        }
    }
    out
}

/// Percent-decode a URI query-component value — the inverse of [`url_encode`].
#[allow(dead_code)]
fn url_decode(s: &str) -> anyhow::Result<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s
                .get(i + 1..i + 3)
                .ok_or_else(|| anyhow::anyhow!("url_decode: truncated percent-escape"))?;
            let byte = u8::from_str_radix(hex, 16)
                .map_err(|e| anyhow::anyhow!("url_decode: invalid percent-escape %{hex}: {e}"))?;
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|e| anyhow::anyhow!("url_decode: invalid UTF-8 after percent-decode: {e}"))
}

/// A decoded `meshcore://contact/add` URI — the round-trip counterpart to
/// [`build_contact_add_uri`] / [`build_room_add_uri`].
#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
struct ParsedContactUri {
    name: String,
    pubkey_hex: String,
    node_type: u8,
}

/// Parse a `meshcore://contact/add?name=...&public_key=...&type=...` URI.
///
/// Query parameters may appear in any order. An unrecognized parameter is
/// silently ignored rather than erroring — this parser's own tolerance
/// policy, independent of (and not a stand-in for) the still-unverified
/// upstream companion-app parser (see [`build_room_add_uri`]'s doc comment).
#[allow(dead_code)]
fn parse_contact_uri(uri: &str) -> anyhow::Result<ParsedContactUri> {
    let rest = uri
        .strip_prefix("meshcore://contact/add?")
        .ok_or_else(|| anyhow::anyhow!("not a meshcore://contact/add URI: {uri}"))?;

    let mut name = None;
    let mut pubkey_hex = None;
    let mut node_type = None;
    for pair in rest.split('&') {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("malformed query parameter: {pair}"))?;
        match key {
            "name" => name = Some(url_decode(value)?),
            "public_key" => pubkey_hex = Some(value.to_string()),
            "type" => {
                node_type = Some(
                    value
                        .parse::<u8>()
                        .map_err(|e| anyhow::anyhow!("invalid type value {value}: {e}"))?,
                )
            }
            _ => {} // unrecognized parameter — ignored, not an error
        }
    }
    Ok(ParsedContactUri {
        name: name.ok_or_else(|| anyhow::anyhow!("missing name parameter"))?,
        pubkey_hex: pubkey_hex.ok_or_else(|| anyhow::anyhow!("missing public_key parameter"))?,
        node_type: node_type.ok_or_else(|| anyhow::anyhow!("missing type parameter"))?,
    })
}

// ── GPS status formatting (host `status` command) ───────────────────────────
//
// Mirrors the on-device admin-menu GPS status view (fix state, coordinates +
// age, time-sync state + age) — see firmware `ui::screens::gps_status`'s
// `format_*` helpers for the on-device analogues. Status/display only.

/// Format the `gps fix` line: `"yes"` / `"no"`.
fn format_gps_fix(s: &protocol::provisioning::RspStatusPayload) -> &'static str {
    if s.gps_has_fix {
        "yes"
    } else {
        "no"
    }
}

/// Format the `gps coords` line: `"<lat>, <lon> (age <n>s)"`, or an em-dash
/// placeholder when the device has never obtained a fix.
fn format_gps_coords(s: &protocol::provisioning::RspStatusPayload) -> String {
    if !s.gps_has_fix {
        return "\u{2014}".to_string();
    }
    let lat_deg = s.gps_lat_e7 as f64 / 10_000_000.0;
    let lon_deg = s.gps_lon_e7 as f64 / 10_000_000.0;
    format!(
        "{:.6}, {:.6} (age {}s)",
        lat_deg, lon_deg, s.gps_fix_age_secs
    )
}

/// Format the `gps clock` line: `"synced (age <n>s)"` or `"not synced"`.
fn format_gps_clock(s: &protocol::provisioning::RspStatusPayload) -> String {
    if s.gps_clock_synced {
        format!("synced (age {}s)", s.gps_clock_sync_age_secs)
    } else {
        "not synced".to_string()
    }
}

/// Format the `battery` line: `"<n>% (charging)"` or `"<n>%"`.
///
/// Mirrors the on-device admin-menu battery row and the radio telemetry
/// RESPONSE's battery entries — all three read the same
/// `battery::BatteryStatus` (percent + charging), just formatted for their
/// own surface. See firmware's `battery` module docs for how the reading is
/// derived (ADC voltage divider; charging inferred from a voltage-rise trend,
/// not read from a dedicated hardware signal).
///
/// Gated on `battery_confirmed` (added by
/// `meshcadet-battery-wire-level-confirmed-status-gap` to close the
/// wire-level gap left by
/// `meshcadet-battery-unknown-until-window-settles`): while `false`,
/// `battery_percent` is either a boot-time sag (this boot's first
/// peak-hold window hasn't closed yet) or simply not sampled at all (no
/// battery ADC on an unprovisioned device) — either way not a trustworthy
/// reading yet. An explicit "settling" state, distinct from a genuinely low
/// percent, matching what the on-device header indicator already shows
/// (`Unknown` until confirmed).
fn format_battery(s: &protocol::provisioning::RspStatusPayload) -> String {
    if !s.battery_confirmed {
        return "settling (no confirmed reading yet)".to_string();
    }
    if s.battery_charging {
        format!("{}% (charging)", s.battery_percent)
    } else {
        format!("{}%", s.battery_percent)
    }
}

/// Format the `battery level` line: the coarse bucket name mirroring the
/// on-device header indicator / admin-menu `L:` row
/// (`Unknown`/`Charging`/`Low`/`Partial`/`Full`), from the wire's
/// `battery_level` (`0..=4`, the
/// `firmware_core::ui::battery_indicator::level_to_indicator_level` shape).
/// Added alongside `format_battery`'s `battery_confirmed` gate above
/// (`meshcadet-battery-wire-level-confirmed-status-gap`) so an operator can
/// see the same coarse bucket the device's own screen shows, not just the
/// raw percent. An out-of-range byte (a firmware/host protocol mismatch,
/// not expected in practice) falls back to `"unknown (n)"` rather than
/// panicking.
fn format_battery_level(s: &protocol::provisioning::RspStatusPayload) -> String {
    match s.battery_level {
        0 => "Unknown".to_string(),
        1 => "Charging".to_string(),
        2 => "Low".to_string(),
        3 => "Partial".to_string(),
        4 => "Full".to_string(),
        n => format!("unknown ({n})"),
    }
}

/// Format the diagnostic `battery raw` line: `"<n> mV"`.
///
/// Added 2026-07-05 for the ADC-calibration investigation: unlike
/// `format_battery`'s `battery_percent` (frozen at the pre-charge basis while
/// charging — see firmware `battery` module docs), `battery_raw_mv` is the
/// live, unfrozen ADC-derived pack voltage every time this command runs —
/// the number to compare directly against a multimeter or the charger's
/// charge-complete LED state. Diagnostic-only: not shown on the on-device
/// admin-menu screen.
fn format_battery_raw_mv(s: &protocol::provisioning::RspStatusPayload) -> String {
    format!("{} mV", s.battery_raw_mv)
}

/// Format the `battery held raw` line: `"<n> mV"`.
///
/// Added 2026-07-05: distinct
/// from `format_battery_raw_mv`'s live, rail-contaminated reading, this is
/// the last known non-charge-inflated ("resting") voltage — frozen the
/// instant charging starts, same latch `format_battery`'s percent is derived
/// from. Because USB carries both the host CLI UART and charge power on this
/// board, a live `battery raw` read is always taken with the charger's rail
/// on the pin; this field is the instrument that lets the operator recover
/// the true pre-charge pack voltage despite that constraint (unplug, briefly
/// wait, replug to re-attach the CLI, then read this line).
fn format_battery_held_raw_mv(s: &protocol::provisioning::RspStatusPayload) -> String {
    format!("{} mV", s.battery_held_raw_mv)
}

#[cfg(test)]
mod tests {
    use super::url_encode;
    use super::{
        build_channel_uri, build_contact_add_uri, build_room_add_uri, channel_name_bytes,
        contact_name_bytes, format_battery, format_battery_held_raw_mv, format_battery_level,
        format_battery_raw_mv, format_gps_clock, format_gps_coords, format_gps_fix,
        generate_channel_secret_hex, parse_channel_secret_hex, parse_channel_uri,
        parse_contact_uri, password_truncation_warning, resolve_admin_pin, resolve_channel_secret,
        resolve_guest_password, room_name_bytes, validate_lock_pin, validate_lock_timeout,
        weak_secret_pattern_warning, Cli, Cmd, SecretBits,
    };
    use clap::Parser;
    use protocol::provisioning::RspStatusPayload;

    fn status_with_gps(
        gps_has_fix: bool,
        gps_lat_e7: i32,
        gps_lon_e7: i32,
        gps_fix_age_secs: u32,
        gps_clock_synced: bool,
        gps_clock_sync_age_secs: u32,
    ) -> RspStatusPayload {
        RspStatusPayload {
            provisioned: true,
            pubkey: [0u8; 32],
            contact_count: 0,
            channel_count: 0,
            gps_has_fix,
            gps_lat_e7,
            gps_lon_e7,
            gps_fix_age_secs,
            gps_clock_synced,
            gps_clock_sync_age_secs,
            battery_percent: 0,
            battery_charging: false,
            battery_raw_mv: 0,
            battery_held_raw_mv: 0,
            battery_level: 0,
            battery_confirmed: true,
        }
    }

    fn status_with_battery(battery_percent: u8, battery_charging: bool) -> RspStatusPayload {
        status_with_battery_raw_mv(battery_percent, battery_charging, 0)
    }

    fn status_with_battery_raw_mv(
        battery_percent: u8,
        battery_charging: bool,
        battery_raw_mv: u16,
    ) -> RspStatusPayload {
        status_with_battery_raw_and_held_mv(battery_percent, battery_charging, battery_raw_mv, 0)
    }

    fn status_with_battery_raw_and_held_mv(
        battery_percent: u8,
        battery_charging: bool,
        battery_raw_mv: u16,
        battery_held_raw_mv: u16,
    ) -> RspStatusPayload {
        status_with_battery_level_confirmed(
            battery_percent,
            battery_charging,
            battery_raw_mv,
            battery_held_raw_mv,
            0,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn status_with_battery_level_confirmed(
        battery_percent: u8,
        battery_charging: bool,
        battery_raw_mv: u16,
        battery_held_raw_mv: u16,
        battery_level: u8,
        battery_confirmed: bool,
    ) -> RspStatusPayload {
        RspStatusPayload {
            provisioned: true,
            pubkey: [0u8; 32],
            contact_count: 0,
            channel_count: 0,
            gps_has_fix: false,
            gps_lat_e7: 0,
            gps_lon_e7: 0,
            gps_fix_age_secs: 0,
            gps_clock_synced: false,
            gps_clock_sync_age_secs: 0,
            battery_percent,
            battery_charging,
            battery_raw_mv,
            battery_held_raw_mv,
            battery_level,
            battery_confirmed,
        }
    }

    #[test]
    fn gps_fix_never_had_fix() {
        let s = status_with_gps(false, 0, 0, 0, false, 0);
        assert_eq!(format_gps_fix(&s), "no");
        assert_eq!(format_gps_coords(&s), "\u{2014}");
    }

    #[test]
    fn gps_fix_and_coords_with_age() {
        let s = status_with_gps(true, 481_173_000, 115_166_667, 42, false, 0);
        assert_eq!(format_gps_fix(&s), "yes");
        assert_eq!(format_gps_coords(&s), "48.117300, 11.516667 (age 42s)");
    }

    #[test]
    fn gps_clock_never_synced() {
        let s = status_with_gps(false, 0, 0, 0, false, 0);
        assert_eq!(format_gps_clock(&s), "not synced");
    }

    #[test]
    fn gps_clock_synced_shows_age() {
        let s = status_with_gps(true, 0, 0, 0, true, 300);
        assert_eq!(format_gps_clock(&s), "synced (age 300s)");
    }

    #[test]
    fn battery_not_charging_shows_bare_percent() {
        let s = status_with_battery(82, false);
        assert_eq!(format_battery(&s), "82%");
    }

    #[test]
    fn battery_charging_appends_suffix() {
        let s = status_with_battery(14, true);
        assert_eq!(format_battery(&s), "14% (charging)");
    }

    #[test]
    fn battery_zero_percent_formats_cleanly() {
        let s = status_with_battery(0, false);
        assert_eq!(format_battery(&s), "0%");
    }

    #[test]
    fn battery_full_charge_formats_cleanly() {
        let s = status_with_battery(100, true);
        assert_eq!(format_battery(&s), "100% (charging)");
    }

    #[test]
    fn battery_raw_mv_formats_with_unit_suffix() {
        let s = status_with_battery_raw_mv(36, false, 3624);
        assert_eq!(format_battery_raw_mv(&s), "3624 mV");
    }

    #[test]
    fn battery_raw_mv_defaults_to_zero_when_unset() {
        let s = status_with_battery(0, false);
        assert_eq!(format_battery_raw_mv(&s), "0 mV");
    }

    #[test]
    fn battery_held_raw_mv_formats_with_unit_suffix() {
        // The held/last-unplugged reading is distinct from the live raw_mv —
        // exercise a case where the two differ, matching the real scenario
        // this field exists for (charging: live shows the contaminated rail,
        // held shows the frozen pre-charge basis).
        let s = status_with_battery_raw_and_held_mv(36, true, 4888, 3624);
        assert_eq!(format_battery_held_raw_mv(&s), "3624 mV");
        assert_eq!(format_battery_raw_mv(&s), "4888 mV");
    }

    #[test]
    fn battery_held_raw_mv_defaults_to_zero_when_unset() {
        let s = status_with_battery(0, false);
        assert_eq!(format_battery_held_raw_mv(&s), "0 mV");
    }

    // ── battery_level / battery_confirmed (settling-vs-low wire gap) ───────

    #[test]
    fn battery_unconfirmed_shows_settling_not_a_percent() {
        // A boot-settling read must never be misrenderable as a real (and
        // possibly falsely low) percentage — this is the exact wire-level
        // gap `meshcadet-battery-wire-level-confirmed-status-gap` closes.
        // Percent is deliberately set LOW here (a boot-sag value) to prove
        // the settling text wins over it, not just that it wins when the
        // percent happens to look fine.
        let s = status_with_battery_level_confirmed(3, false, 0, 0, 0, false);
        let out = format_battery(&s);
        assert!(
            out.contains("settling"),
            "expected a settling indication, got {out:?}"
        );
        assert!(
            !out.contains('%'),
            "an unconfirmed reading must not render as a percentage: {out:?}"
        );
    }

    #[test]
    fn battery_confirmed_shows_ordinary_percent_even_when_low() {
        // Once confirmed, a genuinely low percent renders normally — the
        // settling text must NOT mask a real Low reading.
        let s = status_with_battery_level_confirmed(3, false, 0, 0, 2, true);
        assert_eq!(format_battery(&s), "3%");
    }

    #[test]
    fn battery_confirmed_charging_still_shows_charging_suffix() {
        let s = status_with_battery_level_confirmed(50, true, 0, 0, 1, true);
        assert_eq!(format_battery(&s), "50% (charging)");
    }

    #[test]
    fn format_battery_level_maps_every_wire_value() {
        for (level, want) in [
            (0u8, "Unknown"),
            (1, "Charging"),
            (2, "Low"),
            (3, "Partial"),
            (4, "Full"),
        ] {
            let s = status_with_battery_level_confirmed(0, false, 0, 0, level, true);
            assert_eq!(format_battery_level(&s), want);
        }
    }

    #[test]
    fn format_battery_level_falls_back_on_out_of_range_byte() {
        let s = status_with_battery_level_confirmed(0, false, 0, 0, 200, true);
        assert_eq!(format_battery_level(&s), "unknown (200)");
    }

    #[test]
    fn url_encode_passes_unreserved() {
        assert_eq!(url_encode("MeshCadet-AB_1.2~3"), "MeshCadet-AB_1.2~3");
    }

    #[test]
    fn url_encode_escapes_space_and_reserved() {
        assert_eq!(url_encode("Mom & Dad"), "Mom%20%26%20Dad");
        assert_eq!(url_encode("a=b#c"), "a%3Db%23c");
    }

    #[test]
    fn url_encode_escapes_utf8_multibyte() {
        // "é" is U+00E9 → UTF-8 0xC3 0xA9
        assert_eq!(url_encode("é"), "%C3%A9");
    }

    /// The identity QR must encode the exact MeshCore companion contact URI
    /// (faq.md §7.5) and be renderable as a QR code without error for a full
    /// 64-hex-char pubkey and a name needing percent-encoding.
    #[test]
    fn identity_uri_builds_and_encodes_as_qr() {
        let pubkey = [0xABu8; 32];
        let pubkey_hex = hex::encode(pubkey);
        let name = "Mom & Dad's T-Deck";
        let uri = format!(
            "meshcore://contact/add?name={}&public_key={}&type=1",
            url_encode(name),
            pubkey_hex,
        );
        assert!(uri.starts_with("meshcore://contact/add?name="));
        assert!(uri.contains(
            "&public_key=abababababababababababababababababababababababababababababababab"
        ));
        assert!(uri.ends_with("&type=1"));
        assert!(!uri.contains(' '), "URI must not contain raw spaces");
        // Must encode as a QR code (byte mode); the companion app scans this.
        qrcode::QrCode::new(uri.as_bytes()).expect("identity URI must encode as a QR code");
    }

    /// Regression anchor: `build_contact_add_uri` ("Format A") must emit
    /// byte-for-byte the same string the inline `format!` call produced
    /// before this mission added Format B alongside it. Any future change to
    /// this literal is a deliberate, reviewed edit — the official MeshCore
    /// companion app depends on this exact query-string shape.
    #[test]
    fn identity_uri_format_is_byte_identical_to_pre_mission() {
        let pubkey_hex = hex::encode([0xABu8; 32]);
        let uri = build_contact_add_uri("Mom & Dad's T-Deck", &pubkey_hex);
        assert_eq!(
            uri,
            "meshcore://contact/add?name=Mom%20%26%20Dad%27s%20T-Deck&public_key=abababababababababababababababababababababababababababababababab&type=1"
        );
    }

    /// Format B's bare card URI (as printed under `--raw`) must be exactly
    /// the `meshcore://<hex>` string `protocol::card_to_uri` renders — no
    /// leading/trailing whitespace, no label, nothing else — so a caller can
    /// pipe it verbatim into `meshcore-cli import_contact`.
    #[test]
    fn card_uri_is_bare_meshcore_scheme_with_no_stray_whitespace() {
        let card = [0x11u8, 0x22, 0x33, 0xAA, 0xBB];
        let mut buf = [0u8; protocol::MAX_CARD_URI_LEN];
        let n = protocol::card_to_uri(&card, &mut buf);
        let uri = std::str::from_utf8(&buf[..n]).unwrap();

        assert_eq!(uri, "meshcore://112233aabb");
        assert_eq!(uri.trim(), uri, "must carry no leading/trailing whitespace");
        assert!(!uri.contains('\n'), "must be a single line");
    }

    /// Format A and Format B must be unambiguously distinguishable to a user
    /// who is copy-pasting: Format A always carries the `contact/add?`
    /// path + query string; Format B is the bare `meshcore://<hex>` scheme
    /// with nothing else after the `//`.
    #[test]
    fn format_a_and_format_b_uris_are_distinguishable() {
        let pubkey_hex = hex::encode([0xCDu8; 32]);
        let format_a = build_contact_add_uri("Cadet", &pubkey_hex);

        let card = [0xCDu8; 4];
        let mut buf = [0u8; protocol::MAX_CARD_URI_LEN];
        let n = protocol::card_to_uri(&card, &mut buf);
        let format_b = std::str::from_utf8(&buf[..n]).unwrap();

        assert!(format_a.contains("contact/add?"));
        assert!(!format_b.contains("contact/add?"));
        assert_ne!(format_a, format_b);
    }

    // ── Room URI (ADR-0002 §7) ────────────────────────────────────────────────

    /// Golden-string test pinning the room URI's exact byte output: same
    /// shape as the `type=1` contact URI, only `type=3` differs.
    #[test]
    fn room_uri_golden_string() {
        let pubkey_hex = hex::encode([0xABu8; 32]);
        let uri = build_room_add_uri("Lobby", &pubkey_hex);
        assert_eq!(
            uri,
            "meshcore://contact/add?name=Lobby&public_key=abababababababababababababababababababababababababababababababab&type=3"
        );
    }

    /// Regression guard: adding the room URI must not change the existing
    /// `type=1` contact URI's byte-for-byte output.
    #[test]
    fn contact_uri_byte_output_unchanged_by_room_uri_addition() {
        let pubkey_hex = hex::encode([0xABu8; 32]);
        let uri = build_contact_add_uri("Mom & Dad's T-Deck", &pubkey_hex);
        assert_eq!(
            uri,
            "meshcore://contact/add?name=Mom%20%26%20Dad%27s%20T-Deck&public_key=abababababababababababababababababababababababababababababababab&type=1"
        );
    }

    #[test]
    fn room_uri_round_trips_through_the_host_cli_parser() {
        let pubkey_hex = hex::encode([0xCDu8; 32]);
        let uri = build_room_add_uri("Mom & Dad's Lobby", &pubkey_hex);
        let parsed = parse_contact_uri(&uri).expect("room URI must parse");
        assert_eq!(parsed.name, "Mom & Dad's Lobby");
        assert_eq!(parsed.pubkey_hex, pubkey_hex);
        assert_eq!(parsed.node_type, 3);
    }

    #[test]
    fn contact_uri_round_trips_through_the_host_cli_parser() {
        let pubkey_hex = hex::encode([0x11u8; 32]);
        let uri = build_contact_add_uri("Alice", &pubkey_hex);
        let parsed = parse_contact_uri(&uri).expect("contact URI must parse");
        assert_eq!(parsed.name, "Alice");
        assert_eq!(parsed.pubkey_hex, pubkey_hex);
        assert_eq!(parsed.node_type, 1);
    }

    #[test]
    fn parse_contact_uri_tolerates_query_param_order() {
        let uri = "meshcore://contact/add?type=3&public_key=aabb&name=Z";
        let parsed = parse_contact_uri(uri).unwrap();
        assert_eq!(parsed.name, "Z");
        assert_eq!(parsed.pubkey_hex, "aabb");
        assert_eq!(parsed.node_type, 3);
    }

    #[test]
    fn parse_contact_uri_rejects_non_contact_scheme() {
        assert!(parse_contact_uri("meshcore://channel/add?name=x").is_err());
    }

    #[test]
    fn parse_contact_uri_rejects_missing_required_param() {
        assert!(parse_contact_uri("meshcore://contact/add?name=x&type=1").is_err());
    }

    // ── Channel URI (ADR-0019 §D9b) ───────────────────────────────────────────

    /// Golden-string test pinning the channel URI's exact byte output:
    /// `meshcadet://` scheme (not `meshcore://`), name first, lowercase
    /// secret, no `bits`/`primary` parameter. Must match
    /// channel-uri.test.mjs's `channel_uri_golden_string` fixture exactly.
    #[test]
    fn channel_uri_golden_string() {
        let uri = build_channel_uri("Family", &"ab".repeat(32));
        assert_eq!(
            uri,
            "meshcadet://channel/add?name=Family&secret=abababababababababababababababababababababababababababababababab"
        );
        assert!(uri.starts_with("meshcadet://channel/add?"));
        assert!(
            !uri.starts_with("meshcore://"),
            "must not be a MeshCore URI"
        );
    }

    #[test]
    fn channel_uri_round_trips_through_the_host_cli_parser() {
        let secret_hex = "cd".repeat(16); // 128-bit
        let uri = build_channel_uri("Mom & Dad's Channel", &secret_hex);
        assert_eq!(
            uri,
            "meshcadet://channel/add?name=Mom%20%26%20Dad%27s%20Channel&secret=cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"
        );
        let parsed = parse_channel_uri(&uri).expect("channel URI must parse");
        assert_eq!(parsed.name, "Mom & Dad's Channel");
        assert_eq!(parsed.secret_hex, secret_hex);
    }

    #[test]
    fn channel_uri_round_trips_multibyte_utf8_name() {
        for name in ["Café", "家族", "Scouts 🏕"] {
            let uri = build_channel_uri(name, &"0f".repeat(32));
            let parsed = parse_channel_uri(&uri).expect("multibyte channel URI must parse");
            assert_eq!(parsed.name, name);
            assert_eq!(parsed.secret_hex, "0f".repeat(32));
        }
    }

    /// An empty name is legal (channels may be unnamed) and round-trips as
    /// `name=` with an empty value.
    #[test]
    fn channel_uri_round_trips_empty_name() {
        let uri = build_channel_uri("", &"11".repeat(16));
        assert_eq!(
            uri,
            "meshcadet://channel/add?name=&secret=11111111111111111111111111111111"
        );
        assert_eq!(parse_channel_uri(&uri).unwrap().name, "");
    }

    /// The builder canonicalizes an uppercase secret to lowercase; the
    /// parser then accepts its own output.
    #[test]
    fn channel_uri_builder_lowercases_the_secret() {
        let uri = build_channel_uri("Family", &"AB".repeat(32));
        assert!(
            uri.ends_with(&"ab".repeat(32)),
            "builder output must be lowercase: {uri}"
        );
        parse_channel_uri(&uri).expect("lowercased output must parse");
    }

    #[test]
    fn parse_channel_uri_accepts_both_secret_widths() {
        let short = parse_channel_uri(&format!(
            "meshcadet://channel/add?name=x&secret={}",
            "0f".repeat(16)
        ))
        .unwrap();
        assert_eq!(
            short.secret_hex.len(),
            32,
            "32-hex (128-bit) secret accepted"
        );
        let long = parse_channel_uri(&format!(
            "meshcadet://channel/add?name=x&secret={}",
            "0f".repeat(32)
        ))
        .unwrap();
        assert_eq!(
            long.secret_hex.len(),
            64,
            "64-hex (256-bit) secret accepted"
        );
    }

    #[test]
    fn parse_channel_uri_tolerates_query_param_order_and_ignores_unknown_params() {
        let parsed = parse_channel_uri(&format!(
            "meshcadet://channel/add?secret={}&extra=1&name=Z",
            "ab".repeat(32)
        ))
        .unwrap();
        assert_eq!(parsed.name, "Z");
        assert_eq!(parsed.secret_hex, "ab".repeat(32));
    }

    #[test]
    fn parse_channel_uri_rejects_uppercase_secret() {
        let upper = format!("meshcadet://channel/add?name=x&secret={}", "AB".repeat(32));
        let err = parse_channel_uri(&upper).expect_err("uppercase hex must be rejected");
        assert!(
            err.to_string().contains("lowercase"),
            "error must say lowercase: {err}"
        );
        let mixed = format!("meshcadet://channel/add?name=x&secret={}", "aB".repeat(32));
        assert!(
            parse_channel_uri(&mixed).is_err(),
            "mixed-case hex must be rejected"
        );
    }

    #[test]
    fn parse_channel_uri_rejects_wrong_scheme_or_path() {
        let secret = "ab".repeat(32);
        assert!(
            parse_channel_uri(&format!("meshcore://channel/add?name=x&secret={secret}")).is_err()
        );
        assert!(
            parse_channel_uri(&format!("meshcadet://contact/add?name=x&secret={secret}")).is_err()
        );
        assert!(parse_channel_uri(&format!(
            "meshcore://contact/add?name=x&public_key={secret}&type=1"
        ))
        .is_err());
    }

    #[test]
    fn parse_channel_uri_rejects_missing_required_params_and_bad_lengths() {
        assert!(parse_channel_uri(&format!(
            "meshcadet://channel/add?secret={}",
            "ab".repeat(32)
        ))
        .is_err());
        assert!(parse_channel_uri("meshcadet://channel/add?name=x").is_err());
        assert!(parse_channel_uri(&format!(
            "meshcadet://channel/add?name=x&secret={}",
            "ab".repeat(15)
        ))
        .is_err());
        assert!(parse_channel_uri(&format!(
            "meshcadet://channel/add?name=x&secret={}",
            "ab".repeat(33)
        ))
        .is_err());
    }

    // ── Channel/contact name-length refusal (ADR-0019 §D9 X-1) ───────────────

    #[test]
    fn channel_name_bytes_accepts_exactly_32_ascii_bytes() {
        let bytes = channel_name_bytes(Some(&"a".repeat(32))).expect("32 bytes must be accepted");
        assert_eq!(bytes.len(), 32);
    }

    #[test]
    fn channel_name_bytes_refuses_33_ascii_bytes() {
        let err = channel_name_bytes(Some(&"a".repeat(33)))
            .expect_err("33 bytes must be refused, never truncated");
        assert_eq!(
            err.to_string(),
            "channel name must be at most 32 bytes (UTF-8); got 33 bytes"
        );
    }

    /// The limit is BYTES, not characters: 16 two-byte characters is exactly
    /// 32 bytes and accepted; 17 is 34 bytes and refused.
    #[test]
    fn channel_name_bytes_counts_utf8_bytes_not_characters() {
        assert!(channel_name_bytes(Some(&"é".repeat(16))).is_ok());
        let err = channel_name_bytes(Some(&"é".repeat(17))).expect_err("34 bytes must be refused");
        assert!(err.to_string().contains("got 34 bytes"), "{err}");
        // 30 ASCII + one 3-byte character = 33 bytes.
        let mixed = format!("{}家", "a".repeat(30));
        assert!(channel_name_bytes(Some(&mixed)).is_err());
    }

    #[test]
    fn channel_name_bytes_accepts_empty_and_absent_names() {
        assert_eq!(channel_name_bytes(None).unwrap(), Vec::<u8>::new());
        assert_eq!(channel_name_bytes(Some("")).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn contact_and_room_name_bytes_match_the_shared_32_byte_rule() {
        assert_eq!(contact_name_bytes("Alice").unwrap(), b"Alice");
        assert_eq!(contact_name_bytes("").unwrap(), Vec::<u8>::new());
        assert!(contact_name_bytes(&"a".repeat(32)).is_ok());
        assert!(contact_name_bytes(&"a".repeat(33)).is_err());
        assert!(room_name_bytes(&"é".repeat(16)).is_ok());
        assert!(room_name_bytes(&"é".repeat(17)).is_err());
        let err = room_name_bytes(&"a".repeat(33)).unwrap_err().to_string();
        assert_eq!(
            err,
            "room name must be at most 32 bytes (UTF-8); got 33 bytes"
        );
    }

    // ── Guest-password resolution (add-room) ──────────────────────────────────

    #[test]
    fn resolve_guest_password_direct_flag() {
        let pw = resolve_guest_password(Some("hunter2"), None, None, false).unwrap();
        assert_eq!(pw, "hunter2");
    }

    #[test]
    fn resolve_guest_password_from_file_strips_trailing_newline() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("meshcadet-test-pw-{}.txt", std::process::id()));
        std::fs::write(&path, "s3cret\n").unwrap();
        let pw = resolve_guest_password(None, Some(path.as_path()), None, false).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(pw, "s3cret");
    }

    #[test]
    fn resolve_guest_password_from_env_var() {
        let var = format!("MESHCADET_TEST_PW_{}", std::process::id());
        std::env::set_var(&var, "envpass");
        let pw = resolve_guest_password(None, None, Some(var.as_str()), false).unwrap();
        std::env::remove_var(&var);
        assert_eq!(pw, "envpass");
    }

    #[test]
    fn resolve_guest_password_missing_env_var_errors() {
        let var = format!("MESHCADET_TEST_PW_MISSING_{}", std::process::id());
        std::env::remove_var(&var);
        let err = resolve_guest_password(None, None, Some(var.as_str()), false).unwrap_err();
        assert!(err.to_string().contains(&var));
    }

    #[test]
    fn resolve_guest_password_rejects_multiple_sources() {
        let err =
            resolve_guest_password(Some("supersecretvalue12345"), None, Some("SOME_VAR"), false)
                .unwrap_err();
        assert!(err.to_string().contains("at most one"));
        // The error message must name the flags, never a candidate value.
        assert!(!err.to_string().contains("supersecretvalue12345"));
    }

    #[test]
    fn resolve_guest_password_file_not_found_error_names_path_not_content() {
        let missing = std::path::Path::new("/nonexistent/meshcadet-test-pw-does-not-exist");
        let err = resolve_guest_password(None, Some(missing), None, false).unwrap_err();
        assert!(err.to_string().contains("password-file"));
    }

    #[test]
    fn password_truncation_warning_none_when_within_limit() {
        // `MAX_ROOM_PASSWORD_LEN` includes the wire NUL terminator
        // (`encode_anon_req_login`'s doc) — only `- 1` bytes ever transmit.
        let effective_limit = protocol::provisioning::MAX_ROOM_PASSWORD_LEN - 1;
        assert_eq!(password_truncation_warning(effective_limit), None);
        assert_eq!(password_truncation_warning(0), None);
    }

    /// REGRESSION (F6): a password of exactly `MAX_ROOM_PASSWORD_LEN` bytes
    /// (the wire constant) is one byte too long once the NUL terminator is
    /// accounted for — it must warn. Before this fix the warning boundary
    /// was `> MAX_ROOM_PASSWORD_LEN`, so this exact, common length (16, a
    /// round number a user is likely to pick) provisioned with no warning
    /// and silently operated as only its first 15 characters.
    #[test]
    fn password_truncation_warning_fires_at_exactly_the_wire_limit() {
        let limit = protocol::provisioning::MAX_ROOM_PASSWORD_LEN;
        let warning = password_truncation_warning(limit)
            .expect("a password of exactly MAX_ROOM_PASSWORD_LEN bytes must warn");
        assert!(warning.contains(&limit.to_string()));
    }

    #[test]
    fn password_truncation_warning_fires_over_limit_without_leaking_the_value() {
        let limit = protocol::provisioning::MAX_ROOM_PASSWORD_LEN;
        let effective_limit = limit - 1;
        let warning = password_truncation_warning(limit + 5).expect("must warn over the limit");
        assert!(warning.contains(&(limit + 5).to_string()));
        assert!(warning.contains(&effective_limit.to_string()));
        assert!(warning.contains("truncat"));
    }

    // ── Channel-secret resolution (add-channel / del-channel) ────────────────

    #[test]
    fn resolve_channel_secret_direct_flag() {
        let secret = resolve_channel_secret(Some("deadbeef"), None, None, false).unwrap();
        assert_eq!(secret, "deadbeef");
    }

    #[test]
    fn resolve_channel_secret_from_file_strips_trailing_newline() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("meshcadet-test-secret-{}.txt", std::process::id()));
        std::fs::write(&path, "abcdef0123456789\n").unwrap();
        let secret = resolve_channel_secret(None, Some(path.as_path()), None, false).unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(secret, "abcdef0123456789");
    }

    #[test]
    fn resolve_channel_secret_from_env_var() {
        let var = format!("MESHCADET_TEST_SECRET_{}", std::process::id());
        std::env::set_var(&var, "cafebabe");
        let secret = resolve_channel_secret(None, None, Some(var.as_str()), false).unwrap();
        std::env::remove_var(&var);
        assert_eq!(secret, "cafebabe");
    }

    #[test]
    fn resolve_channel_secret_missing_env_var_errors() {
        let var = format!("MESHCADET_TEST_SECRET_MISSING_{}", std::process::id());
        std::env::remove_var(&var);
        let err = resolve_channel_secret(None, None, Some(var.as_str()), false).unwrap_err();
        assert!(err.to_string().contains(&var));
    }

    #[test]
    fn resolve_channel_secret_rejects_multiple_sources() {
        let err = resolve_channel_secret(
            Some("00112233445566778899aabbccddeeff"),
            None,
            Some("SOME_VAR"),
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("at most one"));
        // The error message must name the flags, never a candidate value.
        assert!(!err.to_string().contains("00112233445566778899aabbccddeeff"));
    }

    #[test]
    fn resolve_channel_secret_file_not_found_error_names_path_not_content() {
        let missing = std::path::Path::new("/nonexistent/meshcadet-test-secret-does-not-exist");
        let err = resolve_channel_secret(None, Some(missing), None, false).unwrap_err();
        assert!(err.to_string().contains("secret-file"));
    }

    /// REGRESSION guard for the exact-match contract between `add-channel`
    /// and `del-channel` (B1 finding): the file/stdin sources must trim
    /// identically to the direct-flag path (i.e. only a trailing line
    /// ending, nothing else) so a secret round-tripped through
    /// `--secret-file` on `add-channel` still matches on `del-channel`.
    #[test]
    fn resolve_channel_secret_file_and_direct_flag_agree_after_trim() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "meshcadet-test-secret-roundtrip-{}.txt",
            std::process::id()
        ));
        std::fs::write(&path, "1234567890abcdef1234567890abcdef\n").unwrap();
        let from_file = resolve_channel_secret(None, Some(path.as_path()), None, false).unwrap();
        std::fs::remove_file(&path).ok();
        let from_flag =
            resolve_channel_secret(Some("1234567890abcdef1234567890abcdef"), None, None, false)
                .unwrap();
        assert_eq!(from_file, from_flag);
    }

    // ── Admin-PIN resolution (set-pin / reset-pin) ───────────────────────────

    #[test]
    fn resolve_admin_pin_direct_flag() {
        let pin = resolve_admin_pin(Some("1234"), None, None, false, "admin PIN").unwrap();
        assert_eq!(pin, "1234");
    }

    #[test]
    fn resolve_admin_pin_from_file_strips_trailing_newline() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("meshcadet-test-pin-{}.txt", std::process::id()));
        std::fs::write(&path, "5678\n").unwrap();
        let pin = resolve_admin_pin(None, Some(path.as_path()), None, false, "admin PIN").unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(pin, "5678");
    }

    #[test]
    fn resolve_admin_pin_from_env_var() {
        let var = format!("MESHCADET_TEST_PIN_{}", std::process::id());
        std::env::set_var(&var, "9012");
        let pin = resolve_admin_pin(None, None, Some(var.as_str()), false, "admin PIN").unwrap();
        std::env::remove_var(&var);
        assert_eq!(pin, "9012");
    }

    #[test]
    fn resolve_admin_pin_missing_env_var_errors() {
        let var = format!("MESHCADET_TEST_PIN_MISSING_{}", std::process::id());
        std::env::remove_var(&var);
        let err =
            resolve_admin_pin(None, None, Some(var.as_str()), false, "admin PIN").unwrap_err();
        assert!(err.to_string().contains(&var));
    }

    #[test]
    fn resolve_admin_pin_rejects_multiple_sources() {
        let err = resolve_admin_pin(Some("13579"), None, Some("SOME_VAR"), false, "admin PIN")
            .unwrap_err();
        assert!(err.to_string().contains("at most one"));
        // The error message must name the flags, never a candidate value.
        assert!(!err.to_string().contains("13579"));
    }

    #[test]
    fn resolve_admin_pin_file_not_found_error_names_path_not_content() {
        let missing = std::path::Path::new("/nonexistent/meshcadet-test-pin-does-not-exist");
        let err = resolve_admin_pin(None, Some(missing), None, false, "admin PIN").unwrap_err();
        assert!(err.to_string().contains("pin-file"));
    }

    // ── weak_secret_pattern_warning / gen-channel-secret entropy floor ───────

    #[test]
    fn weak_pattern_flags_all_zero() {
        let warning = weak_secret_pattern_warning(&[0u8; 32]);
        assert!(warning.is_some());
        assert!(warning.unwrap().contains("gen-channel-secret"));
    }

    #[test]
    fn weak_pattern_flags_all_same_nonzero_byte() {
        let warning = weak_secret_pattern_warning(&[0xAAu8; 16]);
        assert!(warning.is_some());
    }

    #[test]
    fn weak_pattern_flags_ascending_sequence() {
        let bytes: Vec<u8> = (0..16).collect();
        assert!(weak_secret_pattern_warning(&bytes).is_some());
    }

    #[test]
    fn weak_pattern_flags_descending_sequence() {
        let bytes: Vec<u8> = (0..16).rev().collect();
        assert!(weak_secret_pattern_warning(&bytes).is_some());
    }

    #[test]
    fn weak_pattern_does_not_flag_high_entropy_bytes() {
        // A fixed, non-patterned byte string — not sequential, not a
        // repeated byte. Must NOT warn: this is the "don't block valid
        // high-entropy input" floor the mission scope calls out.
        let bytes: [u8; 16] = [
            0x4f, 0x1a, 0xc3, 0x08, 0x92, 0xe7, 0x15, 0x6b, 0xd4, 0x33, 0xa0, 0x5c, 0x77, 0x0e,
            0xf9, 0x21,
        ];
        assert!(weak_secret_pattern_warning(&bytes).is_none());
    }

    #[test]
    fn weak_pattern_does_not_flag_single_byte() {
        // Degenerate input too short to have a "pattern"; the real length
        // validation in `parse_channel_secret_hex` rejects this separately.
        assert!(weak_secret_pattern_warning(&[0u8]).is_none());
    }

    #[test]
    fn parse_channel_secret_hex_still_accepts_weak_patterns() {
        // The weak-pattern check is a warning, never a rejection — a
        // deliberately weak (or already-provisioned) secret must still
        // parse successfully.
        let (bytes, key_len) = parse_channel_secret_hex(&"00".repeat(32))
            .expect("all-zero secret must still parse (warning only, not a rejection)");
        assert_eq!(key_len, 32);
        assert_eq!(bytes, [0u8; 32]);
    }

    #[test]
    fn gen_channel_secret_128_and_256_round_trip_through_parse() {
        // `gen-channel-secret`'s hex output must compose directly with
        // `parse_channel_secret_hex` (same case, no prefix, exact length).
        for (bits, expected_key_len) in [(SecretBits::Bits128, 16u8), (SecretBits::Bits256, 32u8)] {
            let hex_out = generate_channel_secret_hex(bits);
            assert_eq!(hex_out.len(), bits.byte_len() * 2);
            assert!(hex_out
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

            let (_sec, key_len) =
                parse_channel_secret_hex(&hex_out).expect("gen-channel-secret output must parse");
            assert_eq!(key_len, expected_key_len);
        }
    }

    #[test]
    fn gen_channel_secret_two_calls_differ() {
        // Sanity that this is actually drawing from the RNG each call, not
        // returning a fixed/zeroed buffer.
        let a = generate_channel_secret_hex(SecretBits::Bits256);
        let b = generate_channel_secret_hex(SecretBits::Bits256);
        assert_ne!(a, b);
    }

    // ── validate_lock_pin — host-side 4-digit check, before any byte reaches
    //    the port ──────────────────────────────────────────────────────────

    #[test]
    fn validate_lock_pin_accepts_four_digits() {
        let pin = validate_lock_pin("1234").expect("4 ASCII digits must be accepted");
        assert_eq!(pin, *b"1234");
    }

    #[test]
    fn validate_lock_pin_rejects_wrong_length() {
        let err = validate_lock_pin("123").unwrap_err();
        assert!(err.to_string().contains("exactly 4"));
        assert!(validate_lock_pin("12345").is_err());
        assert!(validate_lock_pin("").is_err());
    }

    #[test]
    fn validate_lock_pin_rejects_non_digit_bytes() {
        assert!(validate_lock_pin("12a4").is_err());
        assert!(validate_lock_pin("12.4").is_err());
        assert!(validate_lock_pin("            ").is_err());
    }

    #[test]
    fn validate_lock_pin_error_never_echoes_the_pin() {
        // Only the byte length may appear in the error — never the PIN
        // value itself (mirrors resolve_admin_pin's non-leak contract).
        let err = validate_lock_pin("abcd").unwrap_err().to_string();
        assert!(!err.contains("abcd"));
    }

    // ── validate_lock_timeout — host-side bound check, bound named in the
    //    error, never silently clamped ───────────────────────────────────

    #[test]
    fn validate_lock_timeout_accepts_the_documented_bounds() {
        assert!(validate_lock_timeout(15).is_ok());
        assert!(validate_lock_timeout(3600).is_ok());
        assert!(validate_lock_timeout(300).is_ok());
    }

    #[test]
    fn validate_lock_timeout_rejects_below_minimum_with_bound_named() {
        let err = validate_lock_timeout(14).unwrap_err().to_string();
        assert!(err.contains("15"), "error must name the lower bound: {err}");
        assert!(
            err.contains("3600"),
            "error must name the upper bound: {err}"
        );
    }

    #[test]
    fn validate_lock_timeout_rejects_above_maximum_with_bound_named() {
        let err = validate_lock_timeout(3601).unwrap_err().to_string();
        assert!(err.contains("15"));
        assert!(err.contains("3600"));
    }

    #[test]
    fn validate_lock_timeout_rejects_zero() {
        assert!(validate_lock_timeout(0).is_err());
    }

    // ── CLI parsing — set-lock-pin / lock-config / lock-status shape ─────────

    #[test]
    fn cli_parses_set_lock_pin() {
        let cli = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "set-lock-pin",
            "--pin",
            "1234",
        ])
        .expect("set-lock-pin must parse");
        match cli.cmd {
            Cmd::SetLockPin { pin, .. } => assert_eq!(pin.as_deref(), Some("1234")),
            other => panic!("expected Cmd::SetLockPin, got {other:?}"),
        }
    }

    #[test]
    fn cli_parses_reset_lock_pin() {
        let cli = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "reset-lock-pin",
            "--pin",
            "5678",
        ])
        .expect("reset-lock-pin must parse");
        assert!(matches!(cli.cmd, Cmd::ResetLockPin { .. }));
    }

    #[test]
    fn cli_parses_lock_config_enable_with_timeout() {
        let cli = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "lock-config",
            "--enable",
            "--timeout",
            "300",
        ])
        .expect("lock-config --enable --timeout must parse");
        match cli.cmd {
            Cmd::LockConfig {
                enable,
                disable,
                timeout,
            } => {
                assert!(enable);
                assert!(!disable);
                assert_eq!(timeout, Some(300));
            }
            other => panic!("expected Cmd::LockConfig, got {other:?}"),
        }
    }

    #[test]
    fn cli_rejects_lock_config_enable_and_disable_together() {
        let result = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "lock-config",
            "--enable",
            "--disable",
            "--timeout",
            "300",
        ]);
        assert!(
            result.is_err(),
            "--enable and --disable must be mutually exclusive at the arg-parsing layer"
        );
    }

    #[test]
    fn cli_rejects_lock_config_disable_with_timeout() {
        let result = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "lock-config",
            "--disable",
            "--timeout",
            "300",
        ]);
        assert!(
            result.is_err(),
            "--disable must not accept --timeout at the arg-parsing layer"
        );
    }

    #[test]
    fn cli_parses_lock_status() {
        let cli = Cli::try_parse_from(["meshcadet", "--port", "/dev/ttyUSB0", "lock-status"])
            .expect("lock-status must parse");
        assert!(matches!(cli.cmd, Cmd::LockStatus));
    }

    // ── CLI parsing — update-contact / update-channel / update-room ─────────

    #[test]
    fn cli_parses_update_contact_telemetry_only() {
        let cli = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "update-contact",
            "--pubkey",
            &"ab".repeat(32),
            "--telemetry",
        ])
        .expect("update-contact --telemetry must parse");
        match cli.cmd {
            Cmd::UpdateContact {
                pubkey,
                name,
                telemetry,
                no_telemetry,
            } => {
                assert_eq!(pubkey, "ab".repeat(32));
                assert!(name.is_none());
                assert!(telemetry);
                assert!(!no_telemetry);
            }
            other => panic!("expected Cmd::UpdateContact, got {other:?}"),
        }
    }

    #[test]
    fn cli_parses_update_contact_name_only_and_no_telemetry() {
        let cli = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "update-contact",
            "--pubkey",
            &"cd".repeat(32),
            "--name",
            "Alice Renamed",
            "--no-telemetry",
        ])
        .expect("update-contact --name --no-telemetry must parse");
        match cli.cmd {
            Cmd::UpdateContact {
                name,
                telemetry,
                no_telemetry,
                ..
            } => {
                assert_eq!(name.as_deref(), Some("Alice Renamed"));
                assert!(!telemetry);
                assert!(no_telemetry);
            }
            other => panic!("expected Cmd::UpdateContact, got {other:?}"),
        }
    }

    #[test]
    fn cli_rejects_update_contact_telemetry_and_no_telemetry_together() {
        let result = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "update-contact",
            "--pubkey",
            &"ab".repeat(32),
            "--telemetry",
            "--no-telemetry",
        ]);
        assert!(
            result.is_err(),
            "--telemetry and --no-telemetry must be mutually exclusive at the arg-parsing layer"
        );
    }

    #[test]
    fn cli_parses_update_channel_and_update_room() {
        let channel = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "update-channel",
            "--secret-stdin",
            "--name",
            "family-renamed",
        ])
        .expect("update-channel must parse");
        match channel.cmd {
            Cmd::UpdateChannel {
                secret_stdin, name, ..
            } => {
                assert!(secret_stdin);
                assert_eq!(name, "family-renamed");
            }
            other => panic!("expected Cmd::UpdateChannel, got {other:?}"),
        }

        let room = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "update-room",
            "--pubkey",
            &"ef".repeat(32),
            "--name",
            "Lobby Renamed",
        ])
        .expect("update-room must parse");
        match room.cmd {
            Cmd::UpdateRoom { pubkey, name } => {
                assert_eq!(pubkey, "ef".repeat(32));
                assert_eq!(name, "Lobby Renamed");
            }
            other => panic!("expected Cmd::UpdateRoom, got {other:?}"),
        }
    }

    // ── CLI parsing — set-region shape ──────────────────────────────────────

    #[test]
    fn cli_parses_set_region_name() {
        let cli = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "set-region",
            "--name",
            "seattle",
        ])
        .expect("set-region --name must parse");
        match cli.cmd {
            Cmd::SetRegion { name, clear } => {
                assert_eq!(name.as_deref(), Some("seattle"));
                assert!(!clear);
            }
            other => panic!("expected Cmd::SetRegion, got {other:?}"),
        }
    }

    #[test]
    fn cli_parses_set_region_clear() {
        let cli = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "set-region",
            "--clear",
        ])
        .expect("set-region --clear must parse");
        match cli.cmd {
            Cmd::SetRegion { name, clear } => {
                assert!(clear);
                assert!(name.is_none());
            }
            other => panic!("expected Cmd::SetRegion, got {other:?}"),
        }
    }

    #[test]
    fn cli_rejects_set_region_name_and_clear_together() {
        let result = Cli::try_parse_from([
            "meshcadet",
            "--port",
            "/dev/ttyUSB0",
            "set-region",
            "--name",
            "seattle",
            "--clear",
        ]);
        assert!(
            result.is_err(),
            "--name and --clear must be mutually exclusive at the arg-parsing layer"
        );
    }

    #[test]
    fn region_name_validation_accepts_public_names_and_rejects_private() {
        assert!(protocol::region::validate_region_name(b"seattle").is_ok());
        assert!(protocol::region::validate_region_name(b"#seattle").is_ok());
        assert!(protocol::region::validate_region_name(b"$private").is_err());
        assert!(protocol::region::validate_region_name(b"bad name").is_err());
    }
}
