// SPDX-License-Identifier: GPL-3.0-only
//! NVS journal + boot-apply target for device config backup/restore.
//!
//! On `FRAME_IMPORT_CONFIG_COMMIT` both firmware servers validate the fully
//! staged backup in RAM (no flash writes before COMMIT) and write the entire
//! canonical `.mcbk` blob to NVS namespace `mc_bak`, key `pending` as the
//! single commit point. The device then replies `RSP_OK`, dwells 250 ms, and
//! reboots. Early in `main.rs::run()` — before any config/UI/runtime reader —
//! [`apply_pending_before_boot`] loads that journal, strictly decodes it, and
//! applies it idempotently through the pure `BackupApplyTarget` protocol:
//! device name, region, lock PIN, runtime settings, provisioned config
//! (with `prov=1`), room session-store erasure for old/new room hashes, and
//! finally erasing the journal. Any write failure keeps the journal and fails
//! closed (delays + reboots) so no consumer ever sees a half-applied config;
//! the next boot retries idempotently.
//!
//! Hard exclusions: this module never touches `mc_id`/`seed` (the Ed25519
//! identity seed), history (`mc_hist`), inbound replay, advert timestamp,
//! battery calibration, or GPS baud keys. Only `mc_id`/`name` is written via
//! the identity store.

use esp_idf_svc::nvs::{EspNvs, EspNvsPartition, NvsDefault};
pub use esp_idf_svc::sys::EspError;

use firmware_core::config_backup::{
    encode_backup, BackupApplyTarget, ConfigBackup, MAX_BACKUP_LEN,
};
use firmware_core::config_store::{ProvisionedConfig, MAX_NAME_LEN, ROLE_ROOM};
use firmware_core::pin_menu::RuntimeSettings;
use protocol::provisioning::LOCK_PIN_LEN;
use protocol::region::REGION_NAME_MAX;

use crate::config_store;

const NVS_NAMESPACE: &str = "mc_bak";
const NVS_KEY_PENDING: &str = "pending";

/// Why a live backup could not be built/encoded for export.
#[derive(Debug)]
pub enum LiveBackupError {
    Storage(EspError),
    Invalid(firmware_core::config_backup::BackupError),
}

impl core::fmt::Display for LiveBackupError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Storage(e) => write!(f, "storage read failed: {e:?}"),
            Self::Invalid(e) => write!(f, "live config is not backup-valid: {e}"),
        }
    }
}

/// Build the canonical `.mcbk` bytes for the device's current live/staged
/// configuration. Read-only: never writes any store or touches the identity
/// seed. Logs/callers must use only the returned length, never its bytes.
pub fn build_live_backup_bytes(
    nvs_partition: &EspNvsPartition<NvsDefault>,
    source_pubkey: [u8; 32],
    device_name: &[u8; MAX_NAME_LEN],
    device_name_len: u8,
    config: &ProvisionedConfig,
) -> Result<Vec<u8>, LiveBackupError> {
    let (region_name, region_name_len) =
        crate::region_store::load_name((*nvs_partition).clone()).map_err(LiveBackupError::Storage)?;
    let notif_defaults = (config.notif_defaults.visual, config.notif_defaults.audible);
    let runtime_settings =
        crate::runtime_settings_store::load((*nvs_partition).clone(), notif_defaults)
            .map_err(LiveBackupError::Storage)?;
    let (lock_pin, lock_pin_len) = crate::lock_store::load((*nvs_partition).clone());
    let backup = ConfigBackup::from_device_state(
        source_pubkey,
        device_name,
        device_name_len,
        &region_name,
        region_name_len,
        &runtime_settings,
        lock_pin,
        lock_pin_len,
        config,
    );
    encode_backup(&backup).map_err(LiveBackupError::Invalid)
}

/// Load the pending journal blob, if any. A blob longer than [`MAX_BACKUP_LEN`]
/// surfaces as an NVS read error (fail closed on boot, not truncated).
pub fn load_pending(
    nvs_partition: &EspNvsPartition<NvsDefault>,
) -> Result<Option<Vec<u8>>, EspError> {
    let nvs = EspNvs::new((*nvs_partition).clone(), NVS_NAMESPACE, true)?;
    let mut buf = vec![0u8; MAX_BACKUP_LEN].into_boxed_slice();
    let bytes = match nvs.get_blob(NVS_KEY_PENDING, &mut buf)? {
        Some(bytes) => bytes.to_vec(),
        None => return Ok(None),
    };
    Ok(Some(bytes))
}

/// Write the canonical backup blob as the journal commit point. Idempotent:
/// if the pending journal already holds byte-identical content, no write is
/// performed (repeated COMMIT after a lost reply). Returns whether a write
/// happened.
pub fn write_pending_idempotent(
    nvs_partition: &EspNvsPartition<NvsDefault>,
    canonical: &[u8],
) -> Result<bool, EspError> {
    match load_pending(nvs_partition) {
        Ok(Some(existing)) if existing == canonical => return Ok(false),
        Ok(_) => {}
        Err(e) => {
            log::warn!(
                "config_backup: pending journal read failed before commit ({:?}) — overwriting with new journal",
                e
            );
        }
    }
    let nvs = EspNvs::new((*nvs_partition).clone(), NVS_NAMESPACE, true)?;
    nvs.set_blob(NVS_KEY_PENDING, canonical)?;
    Ok(true)
}

/// Erase the journal (only after every apply step succeeded).
pub fn erase_pending(nvs_partition: &EspNvsPartition<NvsDefault>) -> Result<(), EspError> {
    let nvs = EspNvs::new((*nvs_partition).clone(), NVS_NAMESPACE, true)?;
    nvs.remove(NVS_KEY_PENDING).map(|_| ())
}

/// Hardware NVS implementation of the pure apply target.
struct NvsApplyTarget {
    nvs: EspNvsPartition<NvsDefault>,
}

impl BackupApplyTarget for NvsApplyTarget {
    type Error = anyhow::Error;

    fn old_room_hashes(&mut self) -> Result<Vec<u8>, Self::Error> {
        let cfg = config_store::load_provisioned_config(self.nvs.clone())
            .map_err(|e| anyhow::anyhow!("reading old config for room hashes: {e:?}"))?;
        let mut hashes = Vec::new();
        if let Some(cfg) = cfg {
            let rc = (cfg.room_count as usize).min(cfg.room_extras.len());
            for room in &cfg.room_extras[..rc] {
                hashes.push(room.pubkey[0]);
            }
            let cc = (cfg.contact_count as usize).min(cfg.contacts.len());
            for c in &cfg.contacts[..cc] {
                if c.role == ROLE_ROOM {
                    hashes.push(c.pubkey[0]);
                }
            }
        }
        Ok(hashes)
    }

    fn erase_room_session(&mut self, hash: u8) -> Result<(), Self::Error> {
        crate::room_session::delete_room_session(self.nvs.clone(), hash)
            .map_err(|e| anyhow::anyhow!("erasing room session 0x{hash:02x}: {e:?}"))
    }

    fn write_device_name(&mut self, name: &[u8]) -> Result<(), Self::Error> {
        crate::identity_store::set_name(self.nvs.clone(), name)
            .map_err(|e| anyhow::anyhow!("writing device name: {e:?}"))
    }

    fn write_region(&mut self, name: &[u8]) -> Result<(), Self::Error> {
        if name.len() > REGION_NAME_MAX {
            return Err(anyhow::anyhow!("region name too long"));
        }
        let mut padded = [0u8; REGION_NAME_MAX];
        padded[..name.len()].copy_from_slice(name);
        crate::region_store::save(self.nvs.clone(), &padded, name.len() as u8)
            .map_err(|e| anyhow::anyhow!("writing region: {e:?}"))
    }

    fn write_lock_pin(
        &mut self,
        pin: &[u8; LOCK_PIN_LEN],
        pin_len: u8,
    ) -> Result<(), Self::Error> {
        crate::lock_store::save(self.nvs.clone(), pin, pin_len)
            .map_err(|e| anyhow::anyhow!("writing lock PIN: {e:?}"))
    }

    fn write_runtime_settings(&mut self, settings: &RuntimeSettings) -> Result<(), Self::Error> {
        crate::runtime_settings_store::save(self.nvs.clone(), settings)
            .map_err(|e| anyhow::anyhow!("writing runtime settings: {e:?}"))
    }

    fn write_provisioned_config(&mut self, config: &ProvisionedConfig) -> Result<(), Self::Error> {
        config_store::save_provisioned_config(self.nvs.clone(), config)
            .map_err(|e| anyhow::anyhow!("writing provisioned config: {e:?}"))
    }

    fn erase_journal(&mut self) -> Result<(), Self::Error> {
        erase_pending(&self.nvs).map_err(|e| anyhow::anyhow!("erasing journal: {e:?}"))
    }
}

/// Early-boot journal apply. MUST be called before any config/UI/runtime
/// reader. If a journal exists and cannot be applied, keep it and fail closed
/// (delay + `esp_restart`), never continue into consumers with mixed config.
pub fn apply_pending_before_boot(nvs_partition: &EspNvsPartition<NvsDefault>) {
    let mut pending = match load_pending(nvs_partition) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(e) => {
            log::error!(
                "config_backup: pending journal read failed ({:?}) — failing closed; will retry on next boot",
                e
            );
            fail_closed_reboot();
        }
    };
    let mut target = NvsApplyTarget {
        nvs: (*nvs_partition).clone(),
    };
    let outcome = firmware_core::config_backup::apply_pending_backup(&pending, &mut target);
    for b in &mut pending {
        *b = 0;
    }
    match outcome {
        Ok(report) => log::info!(
            "config_backup: pending journal applied — contacts={} channels={} rooms={} room_sessions_erased={}",
            report.contact_count,
            report.channel_count,
            report.room_count,
            report.room_sessions_erased,
        ),
        Err(e) => {
            log::error!(
                "config_backup: pending journal apply failed ({}) — journal retained, failing closed; will retry on next boot",
                e
            );
            fail_closed_reboot();
        }
    }
}

fn fail_closed_reboot() -> ! {
    // Give the logger a moment to drain the USB-Serial-JTAG TX ring before
    // the reset re-enumerates USB. The journal stays intact for retry.
    esp_idf_hal::delay::FreeRtos::delay_ms(1000);
    unsafe { esp_idf_svc::sys::esp_restart() };
    loop {}
}
