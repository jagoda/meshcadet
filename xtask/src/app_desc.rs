// SPDX-License-Identifier: GPL-3.0-only
//! Verifies the static per-board slug carried in `esp_app_desc_t.version`.
//!
//! ESP-IDF embeds an `esp_app_desc_t` at offset `0x20` of every app image
//! (immediately after the 24-byte image header + 8-byte first-segment header).
//! In a merged flash image the `factory` app starts at `0x10000`, so the same
//! descriptor lands at `0x10020`. This module parses that structure directly
//! from the bytes — no device, boot, or ELF section-table knowledge needed.
//!
//! # Why the version field is a board slug, not a release/build identity
//!
//! ESP-IDF's default `project.cmake` derives `PROJECT_VER` from `git describe`
//! at CMake-configure time. `esp-idf-sys` generates a synthetic CMake project
//! under `firmware/target/`, so that value freezes at whichever worktree state
//! CMake last configured while ordinary source edits only relink the Rust app.
//! It also falls back to `1` when `git describe` fails (the release container),
//! and can permanently bake in a `-dirty` suffix. That makes it useless as an
//! image identity.
//!
//! `firmware/sdkconfig.defaults` therefore selects
//! `CONFIG_APP_PROJECT_VER_FROM_CONFIG=y` with a static per-board value
//! (`tdeck-plus`; the Heltec probe overlay overrides it to `heltec-v4`). A
//! value that cannot go stale is deliberately preferred over a fresh one that
//! can. Both boards are ESP32-S3 with the same USB VID/PID, so this descriptor
//! is the pre-flash channel the flasher will later use to tell images apart.
//!
//! # Not implemented here: the web flasher's own read of these bytes
//!
//! The site flasher still needs its own ~40-line JS parser for this same
//! descriptor (a `DataView` read at `0x10020`/`0x10030` of the downloaded
//! merged image) so it can reject a wrong-board image before writing flash.
//! That is a separate task; this xtask command is the build/release-time gate.

/// `esp_app_desc_t.magic_word` on every ESP32 app image.
pub const APP_DESC_MAGIC: u32 = 0xABCD_5432;

/// `esp_app_desc_t` offset in a standalone app image.
pub const APP_IMAGE_DESC_OFFSET: usize = 0x20;

/// `esp_app_desc_t` offset in a merged flash image (app partition at `0x10000`).
pub const MERGED_IMAGE_DESC_OFFSET: usize = 0x10020;

/// `version[32]` field offset, relative to the start of `esp_app_desc_t`.
pub const VERSION_OFFSET: usize = 0x10;

/// `version[32]` field width, in bytes.
pub const VERSION_LEN: usize = 32;

/// `project_name[32]` field offset, relative to the start of `esp_app_desc_t`.
pub const PROJECT_NAME_OFFSET: usize = 0x30;

/// `project_name[32]` field width, in bytes.
pub const PROJECT_NAME_LEN: usize = 32;

/// The fields of `esp_app_desc_t` this guard cares about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDesc {
    /// `esp_app_desc_t.version` — the static board slug after the sdkconfig
    /// change this guard exists for.
    pub version: String,
    /// `esp_app_desc_t.project_name` — informational in the failure report.
    pub project_name: String,
}

/// Parse the descriptor at `desc_offset`, failing loudly if the magic is
/// absent or the version field is truncated.
pub fn parse_at(bytes: &[u8], desc_offset: usize) -> Result<AppDesc, String> {
    let magic_end = desc_offset + 4;
    let magic_bytes = bytes.get(desc_offset..magic_end).ok_or_else(|| {
        format!(
            "image is {} bytes, too short for the esp_app_desc_t magic at {desc_offset:#x}",
            bytes.len()
        )
    })?;
    let magic = u32::from_le_bytes(magic_bytes.try_into().expect("4-byte slice"));
    if magic != APP_DESC_MAGIC {
        return Err(format!(
            "no esp_app_desc_t magic at {desc_offset:#x}: found 0x{magic:08X}, expected 0x{APP_DESC_MAGIC:08X}"
        ));
    }

    let version_start = desc_offset + VERSION_OFFSET;
    let version_end = version_start + VERSION_LEN;
    let version_bytes = bytes.get(version_start..version_end).ok_or_else(|| {
        format!(
            "truncated esp_app_desc_t at {desc_offset:#x}: image is {} bytes, version field ends at {version_end:#x}",
            bytes.len()
        )
    })?;

    let project_start = desc_offset + PROJECT_NAME_OFFSET;
    let project_end = project_start + PROJECT_NAME_LEN;
    let project_bytes = bytes.get(project_start..project_end).unwrap_or_default();

    Ok(AppDesc {
        version: c_string(version_bytes),
        project_name: c_string(project_bytes),
    })
}

/// Find and parse the descriptor in either a standalone app image or a merged
/// flash image, returning the offset it was found at.
pub fn find(bytes: &[u8]) -> Result<(usize, AppDesc), String> {
    for offset in [APP_IMAGE_DESC_OFFSET, MERGED_IMAGE_DESC_OFFSET] {
        if bytes.len() < offset + 4 {
            continue;
        }
        let magic = u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4-byte slice"));
        if magic == APP_DESC_MAGIC {
            return parse_at(bytes, offset).map(|desc| (offset, desc));
        }
    }

    Err(format!(
        "no esp_app_desc_t magic 0x{APP_DESC_MAGIC:08X} at app-image offset \
         {APP_IMAGE_DESC_OFFSET:#x} or merged-image offset {MERGED_IMAGE_DESC_OFFSET:#x} \
         (file is {} bytes) — is this a raw app/merged .bin, not an ELF or an unrelated file?",
        bytes.len()
    ))
}

/// Verify that the image carries `expected` in `esp_app_desc_t.version`.
pub fn verify(bytes: &[u8], expected: &str) -> Result<(usize, AppDesc), String> {
    let (offset, desc) = find(bytes)?;
    if desc.version != expected {
        return Err(format!(
            "app descriptor at {offset:#x} carries version {:?} (project {:?}), expected board slug {:?}",
            desc.version, desc.project_name, expected
        ));
    }
    Ok((offset, desc))
}

fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_image(desc_offset: usize, version: &str) -> Vec<u8> {
        assert!(version.len() <= VERSION_LEN);
        let mut image = vec![0xA5; desc_offset + 256];
        // Real esp_app_desc_t fields are NUL-padded; 0xA5 here would make every
        // string look as if it ran to the full 32-byte field width.
        image[desc_offset..desc_offset + 256].fill(0);
        image[desc_offset..desc_offset + 4].copy_from_slice(&APP_DESC_MAGIC.to_le_bytes());
        let version_start = desc_offset + VERSION_OFFSET;
        image[version_start..version_start + version.len()].copy_from_slice(version.as_bytes());
        let project_start = desc_offset + PROJECT_NAME_OFFSET;
        image[project_start..project_start + "meshcadet-firmware".len()]
            .copy_from_slice(b"meshcadet-firmware");
        image
    }

    #[test]
    fn parses_standalone_app_image() {
        let image = synthetic_image(APP_IMAGE_DESC_OFFSET, "tdeck-plus");
        let (offset, desc) = verify(&image, "tdeck-plus").expect("descriptor should match");
        assert_eq!(offset, APP_IMAGE_DESC_OFFSET);
        assert_eq!(desc.version, "tdeck-plus");
        assert_eq!(desc.project_name, "meshcadet-firmware");
    }

    #[test]
    fn parses_merged_image_at_app_partition_offset() {
        let mut image = synthetic_image(MERGED_IMAGE_DESC_OFFSET, "heltec-v4");
        // A merged image's bootloader bytes at 0x20 are not a descriptor.
        image[APP_IMAGE_DESC_OFFSET..APP_IMAGE_DESC_OFFSET + 4].copy_from_slice(&[0, 0, 0, 0]);
        let (offset, desc) = verify(&image, "heltec-v4").expect("descriptor should match");
        assert_eq!(offset, MERGED_IMAGE_DESC_OFFSET);
        assert_eq!(desc.version, "heltec-v4");
    }

    #[test]
    fn rejects_missing_magic() {
        let image = vec![0u8; MERGED_IMAGE_DESC_OFFSET + 256];
        let err = verify(&image, "tdeck-plus").expect_err("zero-filled image has no descriptor");
        assert!(err.contains("no esp_app_desc_t magic"), "{err}");
        assert!(err.contains("0x20"), "{err}");
        assert!(err.contains("0x10020"), "{err}");
    }

    #[test]
    fn rejects_wrong_board_slug() {
        let image = synthetic_image(APP_IMAGE_DESC_OFFSET, "tdeck-plus");
        let err = verify(&image, "heltec-v4").expect_err("wrong slug must fail");
        assert!(err.contains("tdeck-plus"), "{err}");
        assert!(err.contains("heltec-v4"), "{err}");
        assert!(err.contains("expected board slug"), "{err}");
    }

    #[test]
    fn rejects_truncated_version_field() {
        let mut image = synthetic_image(APP_IMAGE_DESC_OFFSET, "tdeck-plus");
        image.truncate(APP_IMAGE_DESC_OFFSET + VERSION_OFFSET + 8);
        let err = verify(&image, "tdeck-plus").expect_err("truncated descriptor must fail");
        assert!(err.contains("truncated esp_app_desc_t"), "{err}");
    }

    #[test]
    fn accepts_full_width_non_nul_terminated_version() {
        let version = "x".repeat(VERSION_LEN);
        let image = synthetic_image(APP_IMAGE_DESC_OFFSET, &version);
        let (_, desc) = verify(&image, &version).expect("32-byte version should parse");
        assert_eq!(desc.version, version);
    }
}
