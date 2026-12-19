// SPDX-License-Identifier: GPL-3.0-only
//! Host CLI file / summary / confirmation helpers for device config backups.
//!
//! A `.mcbk` backup is an unencrypted bearer secret (channel keys, room guest
//! passwords, admin PIN, lock PIN). Nothing in this module logs or formats
//! secret bytes: [`format_summary`] emits only non-secret metadata, errors
//! name paths/lengths/rejection reasons, and file reads/writes never echo
//! content.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use firmware_core::config_backup::{
    decode_backup, BackupError, BackupSummary, ConfigBackup, MAX_BACKUP_LEN,
};

/// Read a `.mcbk` file, refusing oversize input before loading it into memory.
pub fn read_backup_file(path: &Path) -> anyhow::Result<Vec<u8>> {
    let meta = fs::metadata(path)
        .with_context(|| format!("reading config backup metadata {}", path.display()))?;
    if !meta.is_file() {
        bail!(
            "config backup path is not a regular file: {}",
            path.display()
        );
    }
    if meta.len() as usize > MAX_BACKUP_LEN {
        bail!(
            "config backup file too large: {} bytes (maximum {} bytes)",
            meta.len(),
            MAX_BACKUP_LEN
        );
    }
    let file = fs::File::open(path)
        .with_context(|| format!("opening config backup {}", path.display()))?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take((MAX_BACKUP_LEN + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading config backup {}", path.display()))?;
    if bytes.len() > MAX_BACKUP_LEN {
        bail!(
            "config backup file too large: {} bytes (maximum {} bytes)",
            bytes.len(),
            MAX_BACKUP_LEN
        );
    }
    if bytes.is_empty() {
        bail!("config backup file is empty");
    }
    Ok(bytes)
}

/// Read + strictly decode/validate a `.mcbk` file. Rejections never include
/// backup bytes/secrets.
pub fn read_and_validate_backup(path: &Path) -> anyhow::Result<(Vec<u8>, ConfigBackup)> {
    let bytes = read_backup_file(path)?;
    let backup =
        decode_backup(&bytes).map_err(|e| anyhow::anyhow!("invalid config backup: {e}"))?;
    Ok((bytes, backup))
}

fn sibling_temp_path(dest: &Path) -> anyhow::Result<PathBuf> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        bail!("output directory does not exist: {}", parent.display());
    }
    let name = dest
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("output path has no file name: {}", dest.display()))?;
    let mut os = name.to_os_string();
    os.push(format!(
        ".tmp-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    Ok(parent.join(os))
}

/// Write `bytes` to `dest` via a sibling mode-0600 temp file, fsync, and
/// atomic rename. Refuses an existing destination unless `force` is set.
/// Removes the temp file on every error path.
pub fn write_backup_atomically(dest: &Path, bytes: &[u8], force: bool) -> anyhow::Result<()> {
    if !force && dest.exists() {
        bail!(
            "output file already exists: {} (pass --force to overwrite)",
            dest.display()
        );
    }
    if dest.is_dir() {
        bail!("output path is a directory: {}", dest.display());
    }

    struct Cleanup(Option<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Some(path) = self.0.take() {
                let _ = fs::remove_file(path);
            }
        }
    }

    let temp = sibling_temp_path(dest)?;
    let mut cleanup = Cleanup(Some(temp.clone()));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&temp)
        .with_context(|| format!("creating temp backup file {}", temp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("setting mode 0600 on {}", temp.display()))?;
    }
    file.write_all(bytes)
        .with_context(|| format!("writing temp backup file {}", temp.display()))?;
    file.sync_all()
        .with_context(|| format!("syncing temp backup file {}", temp.display()))?;
    drop(file);

    if !force && dest.exists() {
        bail!(
            "output file already exists: {} (pass --force to overwrite)",
            dest.display()
        );
    }
    fs::rename(&temp, dest)
        .with_context(|| format!("renaming temp backup file into {}", dest.display()))?;
    cleanup.0 = None;
    // Best-effort parent directory fsync so the rename itself is durable.
    #[cfg(unix)]
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// Format a non-secret summary of a backup. Never includes channel secrets,
/// room guest passwords, admin PIN, or lock PIN values.
pub fn format_summary(s: &BackupSummary) -> String {
    let name = std::str::from_utf8(&s.device_name[..s.device_name_len as usize])
        .unwrap_or("(invalid UTF-8)");
    let region = std::str::from_utf8(&s.region_name[..s.region_name_len as usize])
        .unwrap_or("(invalid UTF-8)");
    let mut out = String::new();
    out.push_str(&format!("backup version   : {}\n", s.version));
    out.push_str(&format!(
        "source pubkey    : {}\n",
        hex::encode(s.source_pubkey)
    ));
    out.push_str(&format!(
        "device name      : {}\n",
        if name.is_empty() { "(unnamed)" } else { name }
    ));
    out.push_str(&format!(
        "region           : {}\n",
        if region.is_empty() { "(none)" } else { region }
    ));
    out.push_str(&format!(
        "contacts         : {}\nchannels         : {}\nrooms            : {}\n",
        s.contact_count, s.channel_count, s.room_count
    ));
    out.push_str(&format!(
        "notifications    : visual={} audible={}\n",
        s.notif_visual, s.notif_audible
    ));
    out.push_str(&format!(
        "screen lock      : {} (timeout {}s, PIN {})\n",
        if s.lock_enabled {
            "enabled"
        } else {
            "disabled"
        },
        s.lock_timeout_s,
        if s.lock_pin_set { "set" } else { "not set" }
    ));
    out.push_str(&format!(
        "admin PIN        : {}\n",
        if s.admin_pin_set { "set" } else { "not set" }
    ));
    out
}

/// Confirmation gate for replacing the whole device configuration.
///
/// `--yes` proceeds immediately. Without it, a non-terminal stdin is refused
/// outright (never silently assumed yes), and an interactive terminal must
/// answer `yes`/`y` (case-insensitive).
pub fn confirm_replacement(
    yes: bool,
    stdin_is_tty: bool,
    read_line: impl FnOnce() -> io::Result<String>,
) -> anyhow::Result<bool> {
    if yes {
        return Ok(true);
    }
    if !stdin_is_tty {
        bail!("replacing the whole device config requires --yes when stdin is not a terminal");
    }
    let line = read_line().context("reading confirmation from stdin")?;
    let answer = line.trim().to_ascii_lowercase();
    Ok(answer == "yes" || answer == "y")
}

/// Convenience wrapper used by tests/CLI for strict decode error reporting.
pub fn decode_error_message(e: BackupError) -> String {
    e.to_string()
}
