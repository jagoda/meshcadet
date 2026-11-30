// SPDX-License-Identifier: GPL-3.0-only
//! Per-board `esp_app_desc_t.version` slug guard over the sdkconfig overlays.
//!
//! # The defect this exists for
//!
//! `firmware/sdkconfig.defaults` selects a STATIC board slug as the image's
//! `esp_app_desc.version` (`CONFIG_APP_PROJECT_VER_FROM_CONFIG=y` +
//! `CONFIG_APP_PROJECT_VER="tdeck-plus"`; see [`crate::app_desc`] for why the
//! version field is a board slug rather than a release identity). Every
//! non-default board is built by appending a per-board overlay to that base
//! file (`ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;sdkconfig.<board>.defaults"`,
//! later files winning), and Kconfig's defaults mechanism is *inheritance*: an
//! overlay that simply forgets to restate `CONFIG_APP_PROJECT_VER` does not
//! fail — it silently keeps `"tdeck-plus"`.
//!
//! That is exactly what shipped: `firmware/sdkconfig.heltec-v4.defaults`
//! flipped the PSRAM bus mode and nothing else, so a real Heltec V4 board build
//! booted reporting `App version: tdeck-plus` — a Heltec image wearing the
//! T-Deck's identity, i.e. passing the one pre-flash check that exists to stop
//! a T-Deck image being written over a Heltec (both are ESP32-S3 parts with the
//! same USB VID/PID). `scripts/build-heltec-v4.sh` had no descriptor gate at
//! all; only the default build did.
//!
//! # What this module is
//!
//! [`BOARD_BUILDS`] is the single board matrix: each board's build name, the
//! sdkconfig overlay stack it is built with, and the slug its image must
//! carry. [`check`] is a static, host-runnable guard over the checked-in files
//! that fails when:
//!
//! - a board's *effective* sdkconfig (base file, then its overlay, later lines
//!   winning — the same resolution order esp-idf-sys uses) would not put that
//!   board's slug in `esp_app_desc.version`;
//! - an overlay is present in `firmware/` but not claimed by [`BOARD_BUILDS`]
//!   (a new board build cannot be added without its slug being guarded);
//! - a matrix entry's `slug` is not the board model's own slug
//!   ([`firmware_core::board::BoardId::slug`] — the string the firmware reports
//!   in `FRAME_RSP_DEVICE_INFO`), which would let the bootloader-visible
//!   descriptor and the provisioner name the same board differently;
//! - an overlay does not set `CONFIG_APP_PROJECT_VER` *itself*, even if it
//!   would end up with the right value through inheritance. Inheriting the
//!   base value is the bug this guard exists to prevent, so it is a
//!   violation by construction; or
//! - a matrix entry names a cargo feature `firmware/Cargo.toml` does not
//!   declare.
//!
//! The built-image half of the same guard is [`crate::app_desc`] driven by
//! `verify-app-desc --board <name>`, which reads the slug back out of an actual
//! app `.bin`. The two are complementary: this one catches the omission before
//! a build starts, that one catches a build that ignored the overlay.

use std::fs;
use std::path::{Path, PathBuf};

use firmware_core::board::BoardId;
use regex::Regex;

/// Base sdkconfig defaults, relative to the repo root. Every board build
/// starts from this file.
pub const BASE_DEFAULTS_REL: &str = "firmware/sdkconfig.defaults";

/// Directory holding the per-board overlays (and the base file above).
pub const OVERLAY_DIR_REL: &str = "firmware";

/// Prefix of a per-board overlay file name: `sdkconfig.<board>.defaults`.
pub const OVERLAY_PREFIX: &str = "sdkconfig.";

/// Suffix of a per-board overlay file name.
pub const OVERLAY_SUFFIX: &str = ".defaults";

/// The Kconfig string symbol that becomes `esp_app_desc_t.version`.
pub const SLUG_SYMBOL: &str = "CONFIG_APP_PROJECT_VER";

/// The Kconfig bool that makes [`SLUG_SYMBOL`] the source of
/// `esp_app_desc_t.version` instead of `git describe`.
pub const FROM_CONFIG_SYMBOL: &str = "CONFIG_APP_PROJECT_VER_FROM_CONFIG";

/// One firmware build that produces a flashable image with an identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardBuild {
    /// Name used by `verify-app-desc --board <name>` and in the reports.
    pub name: &'static str,
    /// Cargo feature selecting the firmware's `BoardVariant`, or `None` for
    /// the default (T-Deck Plus) build.
    pub cargo_feature: Option<&'static str>,
    /// sdkconfig overlay appended after [`BASE_DEFAULTS_REL`], or `None` for a
    /// base-file-only build.
    pub overlay: Option<&'static str>,
    /// Required `esp_app_desc.version` — this board's slug.
    pub slug: &'static str,
    /// This board's PSRAM bus mode, matching `firmware-core`'s
    /// `BoardProfile.psram` (`T_DECK_PLUS_PROFILE` and `HELTEC_V4_R8_PROFILE`
    /// are octal, `HELTEC_V4_R2_PROFILE` is quad). Guarded against the
    /// sdkconfig stack by [`crate::sdkconfig_psram::check`]; it lives here so
    /// the board matrix stays the single place a board's build is described.
    pub psram: crate::sdkconfig_psram::PsramMode,
    /// The board model this build compiles for. Its
    /// [`BoardId::slug`](firmware_core::board::BoardId::slug) is the single
    /// source of truth for `slug`, checked by [`check`] — the firmware reports
    /// that same string in `FRAME_RSP_DEVICE_INFO`, so the descriptor the web
    /// flasher reads and the board the provisioner queries cannot disagree.
    pub board_id: BoardId,
}

/// Every board build whose image identity must be checkable. Adding a board
/// (or a new overlay file) without adding it here is itself a [`check`]
/// violation.
pub const BOARD_BUILDS: &[BoardBuild] = &[
    BoardBuild {
        name: "tdeck-plus",
        cargo_feature: None,
        overlay: None,
        slug: "tdeck-plus",
        psram: crate::sdkconfig_psram::PsramMode::Octal,
        board_id: BoardId::TDeckPlus,
    },
    BoardBuild {
        name: "heltec-v4",
        cargo_feature: Some("board-heltec-v4"),
        overlay: Some("sdkconfig.heltec-v4.defaults"),
        slug: "heltec-v4",
        psram: crate::sdkconfig_psram::PsramMode::Quad,
        board_id: BoardId::HeltecV4,
    },
    BoardBuild {
        name: "heltec-probe",
        cargo_feature: Some("heltec-probe"),
        overlay: Some("sdkconfig.heltec-probe.defaults"),
        slug: "heltec-v4",
        psram: crate::sdkconfig_psram::PsramMode::Quad,
        board_id: BoardId::HeltecV4,
    },
];

/// The default (T-Deck Plus) build — the one whose slug
/// `firmware/sdkconfig.defaults` itself must carry.
pub const DEFAULT_BUILD: &BoardBuild = &BOARD_BUILDS[0];

/// Look up a board build by the name `verify-app-desc --board` accepts.
pub fn build_named(name: &str) -> Option<&'static BoardBuild> {
    BOARD_BUILDS.iter().find(|b| b.name == name)
}

impl BoardBuild {
    /// The absolute path of this build's overlay, if it has one.
    pub fn overlay_path(&self, repo_root: &Path) -> Option<PathBuf> {
        self.overlay
            .map(|o| repo_root.join(OVERLAY_DIR_REL).join(o))
    }
}

/// The effective values of the two app-identity symbols in one sdkconfig
/// stack, after later-wins resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedIdentity {
    /// `CONFIG_APP_PROJECT_VER_FROM_CONFIG`, when set by any file in the stack.
    pub from_config: Option<bool>,
    /// `CONFIG_APP_PROJECT_VER`, when set by any file in the stack.
    pub project_ver: Option<String>,
}

/// Parse the *active* (`KEY=VALUE`, uncommented) assignments of the named
/// symbols out of one sdkconfig file's text, in file order.
fn assignments<'a>(text: &'a str, symbols: &[&str]) -> Vec<(&'a str, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !symbols.contains(&key) {
            continue;
        }
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        out.push((key, value.to_string()));
    }
    out
}

/// Resolve `files`' identity symbols in order, later files (and later lines
/// within a file) winning — exactly how esp-idf-sys applies a `;`-separated
/// `ESP_IDF_SDKCONFIG_DEFAULTS` list.
fn resolve_identity(files: &[&str]) -> ResolvedIdentity {
    let symbols = [SLUG_SYMBOL, FROM_CONFIG_SYMBOL];
    let mut resolved = ResolvedIdentity::default();
    for text in files {
        for (key, value) in assignments(text, &symbols) {
            match key {
                SLUG_SYMBOL => resolved.project_ver = Some(value),
                FROM_CONFIG_SYMBOL => resolved.from_config = Some(value == "y"),
                _ => unreachable!("assignment() only returns the requested symbols"),
            }
        }
    }
    resolved
}

/// The identity symbols a single file sets for itself (no inheritance).
fn own_identity(text: &str) -> ResolvedIdentity {
    resolve_identity(&[text])
}

/// Every `firmware/sdkconfig.*.defaults` file present in the tree, sorted.
fn overlay_files(repo_root: &Path) -> Result<Vec<String>, String> {
    let dir = repo_root.join(OVERLAY_DIR_REL);
    let entries =
        fs::read_dir(&dir).map_err(|e| format!("could not read {}: {e}", dir.display()))?;
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| {
            n.starts_with(OVERLAY_PREFIX)
                && n.ends_with(OVERLAY_SUFFIX)
                && n != "sdkconfig.defaults"
        })
        .collect();
    names.sort();
    Ok(names)
}

/// The cargo features declared by `firmware/Cargo.toml`'s `[features]` table.
fn declared_features(repo_root: &Path) -> Result<Vec<String>, String> {
    let path = repo_root.join(OVERLAY_DIR_REL).join("Cargo.toml");
    let text =
        fs::read_to_string(&path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let key = Regex::new(r"^([A-Za-z0-9_-]+)\s*=").expect("static regex");
    let mut in_features = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_features = trimmed == "[features]";
            continue;
        }
        if !in_features || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(caps) = key.captures(trimmed) {
            if let Some(name) = caps.get(1) {
                out.push(name.as_str().to_string());
            }
        }
    }
    Ok(out)
}

/// The effective app-identity a board build would embed, or the reason it
/// cannot be determined.
pub fn effective_identity(
    repo_root: &Path,
    build: &BoardBuild,
) -> Result<ResolvedIdentity, String> {
    let base_path = repo_root.join(BASE_DEFAULTS_REL);
    let base = fs::read_to_string(&base_path)
        .map_err(|e| format!("could not read {}: {e}", base_path.display()))?;
    let overlay = match build.overlay {
        Some(name) => {
            let path = repo_root.join(OVERLAY_DIR_REL).join(name);
            Some(
                fs::read_to_string(&path)
                    .map_err(|e| format!("could not read {}: {e}", path.display()))?,
            )
        }
        None => None,
    };
    let mut stack = vec![base.as_str()];
    if let Some(text) = overlay.as_deref() {
        stack.push(text);
    }
    Ok(resolve_identity(&stack))
}

/// The slug a board build's image must carry, resolved from the checked-in
/// sdkconfig stack — or the reason it would be mislabelled.
pub fn expected_slug(repo_root: &Path, build: &BoardBuild) -> Result<String, String> {
    let identity = effective_identity(repo_root, build)?;
    let stack = match build.overlay {
        Some(overlay) => format!("{BASE_DEFAULTS_REL} + {OVERLAY_DIR_REL}/{overlay}"),
        None => BASE_DEFAULTS_REL.to_string(),
    };
    match identity.from_config {
        Some(true) => {}
        Some(false) => {
            return Err(format!(
                "{}: {FROM_CONFIG_SYMBOL} resolves to n in {stack}, so esp_app_desc.version \
                 would come from `git describe` instead of the board slug {:?}",
                build.name, build.slug
            ))
        }
        None => {
            return Err(format!(
                "{}: {FROM_CONFIG_SYMBOL} is unset in {stack}, so esp_app_desc.version would \
                 come from `git describe` instead of the board slug {:?}",
                build.name, build.slug
            ))
        }
    }
    identity.project_ver.ok_or_else(|| {
        format!(
            "{}: {SLUG_SYMBOL} is unset in {stack}, so esp_app_desc.version would be whatever \
             esp-idf's default is, not the board slug {:?}",
            build.name, build.slug
        )
    })
}

/// The violation for a matrix entry whose `slug` is not its board model's own
/// slug, or `None` when they agree.
///
/// `firmware_core::device_info` reports [`BoardId::slug`](firmware_core::board::BoardId::slug)
/// in `FRAME_RSP_DEVICE_INFO`, while this module guards the descriptor's
/// `esp_app_desc.version`: the same board answering two different names is
/// precisely the mislabelled-image class this module exists to stop, so the two
/// are checked to be one string, not two that agree by coincidence today.
fn slug_model_mismatch(build: &BoardBuild) -> Option<String> {
    let model_slug = build.board_id.slug();
    (build.slug != model_slug).then(|| {
        format!(
            "board build {:?} declares slug {:?}, but its board model ({:?}) reports \
             {model_slug:?} in FRAME_RSP_DEVICE_INFO — the descriptor slug and the device-info \
             slug must be one string",
            build.name, build.slug, build.board_id
        )
    })
}

/// Run the whole guard over `repo_root`, returning one string per violation.
pub fn check(repo_root: &Path) -> Vec<String> {
    let mut violations = Vec::new();

    let features = match declared_features(repo_root) {
        Ok(f) => f,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };

    // A matrix entry's slug must be the board model's own slug: the firmware
    // reports that string in `FRAME_RSP_DEVICE_INFO` (firmware_core::device_info)
    // while this matrix guards the descriptor's `esp_app_desc.version`. Two
    // answers to "which board is this" must not be able to drift apart, and a
    // typo in either place fails here rather than on a user's bench.
    for build in BOARD_BUILDS {
        if let Some(violation) = slug_model_mismatch(build) {
            violations.push(violation);
        }
    }

    // A matrix entry must name a real cargo feature, so a renamed feature
    // cannot silently turn a board build into a default-feature build (which
    // would carry the wrong BoardVariant *and* the wrong slug).
    for build in BOARD_BUILDS {
        if let Some(feature) = build.cargo_feature {
            if !features.iter().any(|f| f == feature) {
                violations.push(format!(
                    "board build {:?} is selected by cargo feature {feature:?}, which \
                     firmware/Cargo.toml's [features] table does not declare",
                    build.name
                ));
            }
        }
    }

    // Every claimed overlay must exist and must state its own slug. Restating
    // the slug in the overlay is what makes the value reviewable where the
    // board is defined; inheriting the base file's "tdeck-plus" is the shipped
    // bug.
    for build in BOARD_BUILDS {
        let Some(overlay) = build.overlay else {
            continue;
        };
        let path = repo_root.join(OVERLAY_DIR_REL).join(overlay);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                violations.push(format!(
                    "board build {:?} names overlay {overlay:?}, but {}: {e}",
                    build.name,
                    path.display()
                ));
                continue;
            }
        };
        let own = own_identity(&text);
        match own.project_ver.as_deref() {
            Some(slug) if slug == build.slug => {}
            Some(slug) => violations.push(format!(
                "{OVERLAY_DIR_REL}/{overlay} sets {SLUG_SYMBOL}={slug:?}, but board build {:?} \
                 must carry {:?}",
                build.name, build.slug
            )),
            None => violations.push(format!(
                "{OVERLAY_DIR_REL}/{overlay} does not set {SLUG_SYMBOL} — the build would \
                 inherit {BASE_DEFAULTS_REL}'s value, so a {:?} image would ship labelled with \
                 the default board's slug; add {SLUG_SYMBOL}=\"{}\" (it must match the build's \
                 BoardVariant)",
                build.name, build.slug
            )),
        }
    }

    // The base file is the default board's own configuration: it must select
    // FROM_CONFIG and carry the default board's slug.
    match fs::read_to_string(repo_root.join(BASE_DEFAULTS_REL)) {
        Ok(text) => {
            let own = own_identity(&text);
            if own.from_config != Some(true) {
                violations.push(format!(
                    "{BASE_DEFAULTS_REL} does not set {FROM_CONFIG_SYMBOL}=y, so every board \
                     image's esp_app_desc.version would come from `git describe` instead of a \
                     board slug"
                ));
            }
            match own.project_ver.as_deref() {
                Some(slug) if slug == DEFAULT_BUILD.slug => {}
                Some(slug) => violations.push(format!(
                    "{BASE_DEFAULTS_REL} sets {SLUG_SYMBOL}={slug:?}, but the default build's \
                     slug is {:?}",
                    DEFAULT_BUILD.slug
                )),
                None => violations.push(format!(
                    "{BASE_DEFAULTS_REL} does not set {SLUG_SYMBOL}, so the default build's \
                     image would carry no board slug (expected {:?})",
                    DEFAULT_BUILD.slug
                )),
            }
        }
        Err(e) => violations.push(format!(
            "could not read {}: {e}",
            repo_root.join(BASE_DEFAULTS_REL).display()
        )),
    }

    // An overlay on disk that no matrix entry claims would be a board build
    // with an unguarded identity: exactly the hole this module closes.
    match overlay_files(repo_root) {
        Ok(present) => {
            for name in present {
                let claimed = BOARD_BUILDS
                    .iter()
                    .any(|b| b.overlay.is_some_and(|o| o == name));
                if !claimed {
                    violations.push(format!(
                        "{OVERLAY_DIR_REL}/{name} is an sdkconfig overlay that no board build in \
                         xtask's BOARD_BUILDS claims — its image identity slug is therefore \
                         unguarded; add the board to BOARD_BUILDS (and give the overlay its own \
                         {SLUG_SYMBOL})"
                    ));
                }
            }
        }
        Err(e) => violations.push(e),
    }

    // Finally: resolve each board's *effective* stack, the value esp-idf-sys
    // will actually compile in.
    for build in BOARD_BUILDS {
        match expected_slug(repo_root, build) {
            Ok(slug) if slug == build.slug => {}
            Ok(slug) => violations.push(format!(
                "board build {:?} would embed esp_app_desc.version={slug:?}, not {:?} — its \
                 sdkconfig stack resolves to the wrong slug",
                build.name, build.slug
            )),
            Err(e) => violations.push(e),
        }
    }

    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const BASE: &str = r#"
# base defaults
CONFIG_APP_PROJECT_VER_FROM_CONFIG=y
CONFIG_APP_PROJECT_VER="tdeck-plus"
"#;

    const HELTEC_OVERLAY: &str = r#"
# overlay
CONFIG_SPIRAM_MODE_QUAD=y
CONFIG_APP_PROJECT_VER="heltec-v4"
"#;

    const PROBE_OVERLAY: &str = r#"
CONFIG_SPIRAM_MODE_QUAD=y
CONFIG_APP_PROJECT_VER="heltec-v4"
"#;

    const CARGO_TOML: &str = r#"
[package]
name = "firmware"

[features]
default = []

# a comment that must not be parsed as a feature
hil = []
diagnostics = ["firmware-core/diagnostics"]
heltec-probe = ["firmware-core/heltec-probe"]
board-heltec-v4 = []
"#;

    fn fixture_root() -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "xtask-board-slug-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("firmware")).unwrap();
        dir
    }

    /// Write the healthy fixture: base + both overlays + Cargo features.
    fn write_healthy(root: &Path) {
        fs::write(root.join("firmware/Cargo.toml"), CARGO_TOML).unwrap();
        fs::write(root.join("firmware/sdkconfig.defaults"), BASE).unwrap();
        fs::write(
            root.join("firmware/sdkconfig.heltec-v4.defaults"),
            HELTEC_OVERLAY,
        )
        .unwrap();
        fs::write(
            root.join("firmware/sdkconfig.heltec-probe.defaults"),
            PROBE_OVERLAY,
        )
        .unwrap();
    }

    fn cleanup(root: &Path) {
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn healthy_tree_has_no_violations() {
        let root = fixture_root();
        write_healthy(&root);
        let violations = check(&root);
        cleanup(&root);
        assert!(
            violations.is_empty(),
            "unexpected violations: {violations:?}"
        );
    }

    #[test]
    fn checks_the_real_tree() {
        let violations = check(&crate::repo_root_from_manifest_dir());
        assert!(
            violations.is_empty(),
            "checked-in sdkconfig overlays are unguarded:\n{}",
            violations
                .iter()
                .map(|v| format!("  - {v}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    /// The shipped bug: an overlay that forgets its slug inherits
    /// "tdeck-plus" and the image ships mislabelled. This is the negative
    /// test for the guard.
    #[test]
    fn overlay_missing_its_slug_is_a_violation_even_though_it_inherits_the_base() {
        let root = fixture_root();
        write_healthy(&root);
        // Exactly `sdkconfig.heltec-v4.defaults` as it shipped: PSRAM mode
        // only, no CONFIG_APP_PROJECT_VER.
        fs::write(
            root.join("firmware/sdkconfig.heltec-v4.defaults"),
            "CONFIG_SPIRAM_MODE_QUAD=y\n# CONFIG_SPIRAM_MODE_OCT is not set\n",
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations
                .iter()
                .any(|v| v.contains("sdkconfig.heltec-v4.defaults")
                    && v.contains(SLUG_SYMBOL)
                    && v.contains("inherit")),
            "expected a missing-slug violation naming the overlay, got: {violations:?}"
        );
        // The effective-stack check must also fire: inheritance really would
        // produce the wrong slug, not just look suspicious statically.
        assert!(
            violations.iter().any(|v| v.contains("tdeck-plus")),
            "expected the resolved stack to be reported as tdeck-plus, got: {violations:?}"
        );
    }

    #[test]
    fn overlay_with_the_wrong_slug_is_a_violation() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.heltec-probe.defaults"),
            "CONFIG_APP_PROJECT_VER=\"tdeck-plus\"\n",
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations
                .iter()
                .any(|v| v.contains("heltec-probe.defaults") && v.contains("tdeck-plus")),
            "expected a wrong-slug violation, got: {violations:?}"
        );
    }

    #[test]
    fn unclaimed_overlay_is_a_violation() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.new-board.defaults"),
            "CONFIG_APP_PROJECT_VER=\"new-board\"\n",
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations
                .iter()
                .any(|v| v.contains("sdkconfig.new-board.defaults") && v.contains("BOARD_BUILDS")),
            "expected an unclaimed-overlay violation, got: {violations:?}"
        );
    }

    #[test]
    fn base_file_without_from_config_is_a_violation() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.defaults"),
            "CONFIG_APP_PROJECT_VER=\"tdeck-plus\"\n",
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations
                .iter()
                .any(|v| v.contains("sdkconfig.defaults") && v.contains(FROM_CONFIG_SYMBOL)),
            "expected a from-config violation, got: {violations:?}"
        );
    }

    #[test]
    fn matrix_feature_must_exist_in_cargo_toml() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/Cargo.toml"),
            "[features]\nheltec-probe = []\n",
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations
                .iter()
                .any(|v| v.contains("board-heltec-v4") && v.contains("does not declare")),
            "expected a missing-feature violation, got: {violations:?}"
        );
    }

    /// Later files win — the resolution order esp-idf-sys uses for a
    /// `;`-separated `ESP_IDF_SDKCONFIG_DEFAULTS` list.
    #[test]
    fn later_files_win_in_the_overlay_stack() {
        let resolved = resolve_identity(&[BASE, HELTEC_OVERLAY]);
        assert_eq!(resolved.from_config, Some(true));
        assert_eq!(resolved.project_ver.as_deref(), Some("heltec-v4"));

        // And the reverse order really does lose, so the test above is not
        // vacuous.
        let resolved = resolve_identity(&[HELTEC_OVERLAY, BASE]);
        assert_eq!(resolved.project_ver.as_deref(), Some("tdeck-plus"));
    }

    /// Commented-out and `# ... is not set` lines are not assignments.
    #[test]
    fn commented_lines_are_ignored() {
        let text = "# CONFIG_APP_PROJECT_VER is not set\n#CONFIG_APP_PROJECT_VER=\"x\"\n";
        assert_eq!(own_identity(text), ResolvedIdentity::default());
    }

    #[test]
    fn unknown_board_name_is_none() {
        assert!(build_named("no-such-board").is_none());
        assert_eq!(build_named("heltec-v4").map(|b| b.slug), Some("heltec-v4"));
    }

    /// The descriptor slug and the device-info slug are the SAME string, by
    /// construction: each matrix entry's slug is its board model's own
    /// `BoardId::slug`, and the two lists cover exactly the same set of boards.
    ///
    /// `firmware_core::device_info` reports that model slug in
    /// `FRAME_RSP_DEVICE_INFO`, so this is what makes "the board the flasher's
    /// descriptor names" and "the board the provisioner queries" one answer
    /// instead of two constants that merely happen to agree today.
    #[test]
    fn board_id_slugs_match_the_board_build_matrix() {
        use firmware_core::board::ALL_BOARD_IDS;
        use std::collections::BTreeSet;

        for build in BOARD_BUILDS {
            assert_eq!(
                build.slug,
                build.board_id.slug(),
                "board build {:?} must carry its board model's slug",
                build.name
            );
        }

        let model_slugs: BTreeSet<&str> = ALL_BOARD_IDS.iter().map(|id| id.slug()).collect();
        let build_slugs: BTreeSet<&str> = BOARD_BUILDS.iter().map(|b| b.slug).collect();
        assert_eq!(
            model_slugs, build_slugs,
            "every board model's slug must be a slug some BOARD_BUILDS entry builds for, and \
             vice versa"
        );
    }

    /// The tie above is enforced by the real gate too, not just by this test.
    /// A matrix entry whose slug drifts from its board model is a violation.
    #[test]
    fn matrix_slug_disagreeing_with_its_board_model_is_a_violation() {
        let typo = BoardBuild {
            name: "heltec-v4",
            cargo_feature: Some("board-heltec-v4"),
            overlay: Some("sdkconfig.heltec-v4.defaults"),
            slug: "heltec-v5",
            psram: crate::sdkconfig_psram::PsramMode::Quad,
            board_id: BoardId::HeltecV4,
        };
        let violation = slug_model_mismatch(&typo).expect("a drifted slug must be reported");
        assert!(violation.contains("heltec-v5"), "got: {violation}");
        assert!(violation.contains("heltec-v4"), "got: {violation}");
        assert!(
            violation.contains("FRAME_RSP_DEVICE_INFO"),
            "got: {violation}"
        );

        // The real matrix must be clean, so the check is not vacuous.
        for build in BOARD_BUILDS {
            assert_eq!(slug_model_mismatch(build), None, "{build:?}");
        }
    }
}
