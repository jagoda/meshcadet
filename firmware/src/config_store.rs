// SPDX-License-Identifier: GPL-3.0-only
//! Firmware-side provisioning config store — NVS-backed flash persistence.
//!
//! The blob codec (`serialize_config`/`deserialize_config`) and every
//! provisioned-config struct (`Contact`/`Channel`/`RoomExtra`/
//! `ProvisionedConfig`) are pure byte-slice/in-memory functions with no NVS
//! dependency; they now live in [`firmware_core::config_store`] so their
//! tests execute under `cargo test --workspace` (this crate is a detached,
//! cross-compiled workspace — see `Cargo.toml`'s doc comment — so a
//! `#[cfg(test)]` block written here would type-check but never run). See
//! that module's doc for the blob layout, the v0x02→v0x03 forward-migration
//! contract, and the `MAX_BLOB_LEN` budget. This file keeps the `EspNvs`
//! read/write wrapper, which needs a real NVS partition. `pub use
//! firmware_core::config_store::*;` below re-exports the pure half so every
//! existing call site resolves unchanged. See
//! `docs/adr/0005-firmware-core-extraction.md`.
//!
//! # NVS layout
//!
//! | Namespace | Key          | Type  | Contents                               |
//! |-----------|--------------|-------|----------------------------------------|
//! | `mc_cfg`  | `prov`       | u8    | 0 = unprovisioned, 1 = provisioned    |
//! | `mc_cfg`  | `cfg_blob`   | blob  | Serialised `ProvisionedConfig` binary  |
//!
//! The `prov` flag is written to `1` only by [`mark_provisioned`] /
//! [`save_provisioned_config`], which persists the config blob first.  Reads at
//! boot check the flag first; a missing or zero flag means UNPROVISIONED.

use esp_idf_svc::nvs::{EspNvs, EspNvsPartition, NvsDefault};
pub use esp_idf_svc::sys::EspError;
use protocol::channel_hash_var;

pub use firmware_core::config_store::*;

// ── NVS keys ─────────────────────────────────────────────────────────────────

const NVS_NAMESPACE: &str = "mc_cfg";
const NVS_KEY_PROV_FLAG: &str = "prov";
const NVS_KEY_CFG_BLOB: &str = "cfg_blob";

// ── Public API ─────────────────────────────────────────────────────────────────

/// Check whether this device has been provisioned (flash flag is set).
///
/// Does NOT load the full config blob; suitable for the boot gate.
pub fn is_provisioned(nvs_partition: EspNvsPartition<NvsDefault>) -> Result<bool, EspError> {
    let nvs = EspNvs::new(nvs_partition, NVS_NAMESPACE, true)?;
    Ok(nvs.get_u8(NVS_KEY_PROV_FLAG)?.unwrap_or(0) == 1)
}

/// Load the provisioned config from NVS.
///
/// Returns `Ok(None)` if the device is unprovisioned (or if the blob is
/// missing / corrupt — in which case reprovisioning is required).
/// Returns `Ok(Some(config))` if the device is provisioned and the blob
/// deserialises without error. Accepts both the current ([`CFG_VERSION`])
/// and the pre-room-server ([`CFG_VERSION_V2`]) blob format — see
/// [`firmware_core::config_store`]'s "Forward migration" doc section;
/// [`deserialize_config_checked`] itself dispatches on the version byte.
///
/// A record that is *rejected* (malformed lengths/counts, unknown version,
/// truncated) is logged with the offending field named, reported as
/// `Ok(None)`, and has the provisioned flag CLEARED so the next boot comes up
/// UNPROVISIONED — REJECT AND FALL BACK, never a half-applied config. See
/// [`firmware_core::config_store`]'s "Validation at the storage boundary"
/// doc section.
pub fn load_provisioned_config(
    nvs_partition: EspNvsPartition<NvsDefault>,
) -> Result<Option<ProvisionedConfig>, EspError> {
    let nvs = EspNvs::new(nvs_partition.clone(), NVS_NAMESPACE, true)?;

    // Check the provisioned flag first.
    if nvs.get_u8(NVS_KEY_PROV_FLAG)?.unwrap_or(0) != 1 {
        return Ok(None);
    }

    // Read the config blob. Heap-allocated (not a `[0u8; MAX_BLOB_LEN]` stack
    // array): `MAX_BLOB_LEN` is 3544 B (see `firmware_core::config_store`'s
    // "Blob size budget" doc) — see the `boot-pthread-stack-overflow-fix`
    // mission for why a buffer this size has no business living on a
    // constrained pthread stack (`admin_server`/`prov_server` both call
    // through here).
    let mut blob = vec![0u8; MAX_BLOB_LEN].into_boxed_slice();
    let bytes = match nvs.get_blob(NVS_KEY_CFG_BLOB, &mut blob)? {
        Some(bytes) => bytes,
        None => {
            // Provisioned flag was set but blob is missing — inconsistent NVS state.
            log::warn!("config_store: prov flag set but cfg_blob absent — treating as unprovisioned");
            return Ok(None);
        }
    };

    // REJECT AND FALL BACK — never a half-configured device.
    //
    // The stored record is hostile input (a torn write, a partially-written
    // blob from an older build, bit rot): `deserialize_config_checked`
    // validates every count/length/selector byte against its capacity and
    // against the real buffer length before any of it is trusted, and reports
    // WHICH field was inconsistent. A record that fails is not repaired and
    // not partially applied — the device comes up UNPROVISIONED, which is a
    // recoverable state (the host can re-provision), unlike a boot loop from
    // a panic on an unvalidated length field.
    match deserialize_config_checked(bytes) {
        Ok(mut cfg) => {
            // ADR-0019 §D3 layer 3: repair-on-boot for a legacy/corrupted blob
            // whose `primary` flag was already lost — a non-empty channel list
            // with no default is normalised IN MEMORY to "entry 0 is the
            // default", logged once at info. Deliberately NO NVS write here: a
            // boot-time save would flash-wear on every boot and could race the
            // admin thread's first write. The next admin edit persists the
            // repaired flag (the save is total over the config, so the flag
            // goes with it).
            if cfg.repair_default_channel() {
                let ch = &cfg.channels[0];
                log::info!(
                    "config_store: {} channel(s) with no default — repaired in memory: \
                     entry 0 (0x{:02x}) is the default; the next save persists it",
                    cfg.channel_count,
                    channel_hash_var(&ch.secret[..ch.key_len_resolved()]),
                );
            }
            Ok(Some(cfg))
        }
        Err(reason) => {
            log::warn!(
                "config_store: stored config REJECTED — {reason} ({} bytes) — \
                 treating device as UNPROVISIONED; re-provisioning required",
                bytes.len()
            );
            // Make "absent" true rather than merely reported: clear the
            // provisioned flag so the NEXT boot enters the unprovisioned /
            // provisioning path instead of claiming to be provisioned while
            // enforcing an empty contact allowlist (a state indistinguishable
            // from a healthy device with no contacts — the exact confusion the
            // field report chased). This boot has already passed the gate, so
            // it finishes with no contacts and drops all DMs: the safe
            // direction. `is_provisioned` thereafter reports false, and this
            // same record is never loaded again.
            match clear_provisioned_flag(nvs_partition) {
                Ok(()) => log::warn!(
                    "config_store: provisioned flag cleared — next boot enters the unprovisioned path"
                ),
                Err(e) => log::error!(
                    "config_store: could not clear the provisioned flag ({e:?}) — this record \
                     will be rejected again next boot"
                ),
            }
            Ok(None)
        }
    }
}

/// Save `config` to NVS and set the provisioned flag.
///
/// This is the atomic commit step: the blob is written first, then the flag.
/// If the blob write fails the flag remains unset (UNPROVISIONED state
/// is preserved — a correct invariant). Always persists in the CURRENT
/// (`CFG_VERSION`) format — a device that loaded a migrated v0x02 blob and
/// is then re-saved (e.g. after any admin edit) upgrades forward permanently
/// on this call.
pub fn save_provisioned_config(
    nvs_partition: EspNvsPartition<NvsDefault>,
    config: &ProvisionedConfig,
) -> Result<(), EspError> {
    let nvs = EspNvs::new(nvs_partition, NVS_NAMESPACE, true)?;

    // Serialise the config. Heap-allocated — see `load_provisioned_config`'s
    // matching comment: this is called from deep in the `admin_server`/
    // `prov_server` thread call chain (`run` → `handle_frame` →
    // `persist_or_rollback`/`persist_setting` → here), on top of whatever
    // those threads already have resident, so a 3544 B stack array here was
    // the dominant transient contributor to the boot-time stack overflow.
    let mut blob = vec![0u8; MAX_BLOB_LEN].into_boxed_slice();
    // `serialize_config_into` is TOTAL and clamps: every count is bounded by
    // its capacity and every length/selector field is normalised to a value
    // this firmware's own loader accepts (see `firmware_core::config_store`'s
    // "Validation at the storage boundary" doc). So a `config` corrupted in
    // memory can never write past `blob`, and can never persist a record that
    // bricks the next boot. The buffer is exactly `MAX_BLOB_LEN`, so `None`
    // is structurally unreachable here; refuse to commit rather than write a
    // short/empty blob if that ever changes.
    let Some(blob_len) = serialize_config_into(config, &mut blob) else {
        // ESP_ERR_INVALID_SIZE is the closest existing code for "the data
        // could not be represented at the size the store requires".
        const REFUSED: esp_idf_svc::sys::esp_err_t = esp_idf_svc::sys::ESP_ERR_INVALID_SIZE;
        log::error!(
            "config_store: codec refused to serialise into a {}-byte buffer — config NOT committed",
            MAX_BLOB_LEN
        );
        return Err(EspError::from_infallible::<REFUSED>());
    };

    // Write the blob first, then the flag (atomicity property).
    nvs.set_blob(NVS_KEY_CFG_BLOB, &blob[..blob_len])?;
    nvs.set_u8(NVS_KEY_PROV_FLAG, 1)?;

    log::info!(
        "config_store: provisioning committed — {} contacts, {} channels, {} rooms, blob {} bytes",
        config.contact_count,
        config.channel_count,
        config.room_count,
        blob_len,
    );
    Ok(())
}

/// Clear the provisioned flag (and optionally the blob) — for factory reset.
///
/// After this call, `is_provisioned` returns `false` and the next boot enters
/// the UNPROVISIONED state.
///
/// Two callers, both "treat the stored config as absent" rather than a
/// factory reset: [`load_provisioned_config`]'s malformed-record rejection
/// path (the self-healing fallback — see its doc), and any future factory
/// reset trigger (still none: no menu row, no host command).
pub fn clear_provisioned_flag(nvs_partition: EspNvsPartition<NvsDefault>) -> Result<(), EspError> {
    let nvs = EspNvs::new(nvs_partition, NVS_NAMESPACE, true)?;
    nvs.set_u8(NVS_KEY_PROV_FLAG, 0)?;
    log::info!("config_store: provisioned flag cleared (factory reset path)");
    Ok(())
}
