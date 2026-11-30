// SPDX-License-Identifier: GPL-3.0-only
//! Static guard over the PSRAM symbols in the firmware's sdkconfig defaults.
//!
//! # The defect this exists for
//!
//! `firmware/sdkconfig.defaults` used to enable PSRAM with the LEGACY
//! `CONFIG_ESP32S3_SPIRAM_SUPPORT=y` and never with `CONFIG_SPIRAM=y`. Under
//! the pinned ESP-IDF v5.2.2 the legacy name is not a Kconfig symbol at all
//! (`grep '^config ESP32S3_SPIRAM_SUPPORT'` over `components/` and root
//! `Kconfig` finds nothing); the only thing that gave it meaning was
//! kconfgen's deprecated-option rename table
//! (`components/esp_hw_support/sdkconfig.rename.esp32s3` maps
//! `CONFIG_ESP32S3_SPIRAM_SUPPORT` -> `CONFIG_SPIRAM`), a *textual* rewrite of
//! sdkconfig/defaults files. A from-clean target directory resolved
//! `# CONFIG_SPIRAM is not set`; `components/esp_psram/CMakeLists.txt` only
//! adds `esp_psram.c` (which defines `esp_psram_is_initialized` /
//! `esp_psram_get_size`) when `CONFIG_SPIRAM` is set, while
//! `include/esp_psram.h` declares both unconditionally — so the failure is a
//! LINK error at `firmware/src/board_pins.rs`'s `psram_matches_profile`,
//! which no `cargo check` and no T-Deck-config build ever reaches.
//!
//! Warm `firmware/target` directories masked it: once an sdkconfig exists it
//! outranks the defaults on the next configure and keeps whatever value it
//! already holds, so a tree whose sdkconfig was generated back when the legacy
//! symbol still resolved to `CONFIG_SPIRAM=y` keeps building.
//!
//! # What this guard models, and why it fails on a CLEAN config
//!
//! It resolves the same stack esp-idf-sys applies
//! (`ESP_IDF_SDKCONFIG_DEFAULTS="sdkconfig.defaults;sdkconfig.<board>.defaults"`,
//! later files and later lines winning) and then applies the two Kconfig
//! facts that make the defect possible:
//!
//! 1. `CONFIG_SPIRAM` defaults to `n` and is the only symbol that enables
//!    external PSRAM. The whole SPI RAM menu — the `SPIRAM_MODE_*` choice
//!    included — `depends on SPIRAM`, so a mode without the gate is inert.
//!    The guard therefore treats a stack without an explicit `CONFIG_SPIRAM=y`
//!    as PSRAM-disabled, exactly like a clean kconfgen run, never like a warm
//!    target directory.
//! 2. Every board's bus mode must be *stated* (not inherited from Kconfig's
//!    `default SPIRAM_MODE_QUAD`) and must match the hardware the board table
//!    declares ([`crate::board_slug::BOARD_BUILDS`]'s `psram` field, kept in
//!    step with `firmware-core`'s `BoardProfile.psram`).
//!
//! It also rejects the legacy spelling outright — in `=y` form and in
//! `# ... is not set` form. That is the part that makes this guard
//! regression-proof rather than merely "checks the current tree": the shipped
//! bug would have passed any check that accepted `CONFIG_ESP32S3_SPIRAM_SUPPORT`
//! as an alternative spelling, because under a rename-aware kconfgen it
//! *usually* works (see this module's tests, which pin both directions).
//!
//! Complement, not replacement, for the other firmware gates:
//! `firmware/check-all-features.sh` only ever builds the T-Deck sdkconfig
//! (it deliberately does not pass any board overlay), and `cargo check` never
//! links; this guard is host-only, runs in milliseconds, and is invoked by the
//! `xtask` static-guard battery, by `check-all-features.sh`'s preflight, and as
//! a `cargo test`.

use std::fs;
use std::path::Path;

use crate::board_slug::{BASE_DEFAULTS_REL, BOARD_BUILDS, OVERLAY_DIR_REL};

/// The Kconfig symbol that enables external PSRAM under the pinned ESP-IDF.
pub const SPIRAM_SYMBOL: &str = "CONFIG_SPIRAM";

/// The octal half of Kconfig's `SPIRAM_MODE` choice.
pub const MODE_OCT_SYMBOL: &str = "CONFIG_SPIRAM_MODE_OCT";

/// The quad half of Kconfig's `SPIRAM_MODE` choice.
pub const MODE_QUAD_SYMBOL: &str = "CONFIG_SPIRAM_MODE_QUAD";

/// The pre-ESP-IDF-5 spelling of [`SPIRAM_SYMBOL`]. Not a Kconfig symbol
/// under the pinned IDF: it only ever worked through kconfgen's
/// deprecated-option rename, which is why the guard forbids it rather than
/// treating it as an alias.
pub const LEGACY_SYMBOL: &str = "CONFIG_ESP32S3_SPIRAM_SUPPORT";

/// The PSRAM bus mode a board's build must compile in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsramMode {
    /// Quad SPI PSRAM (Heltec V4 R2 in this repo).
    Quad,
    /// Octal SPI PSRAM (T-Deck Plus and Heltec V4 R8).
    Octal,
}

impl PsramMode {
    /// The Kconfig symbol this mode must resolve to.
    pub const fn symbol(self) -> &'static str {
        match self {
            PsramMode::Quad => MODE_QUAD_SYMBOL,
            PsramMode::Octal => MODE_OCT_SYMBOL,
        }
    }

    /// The other half of the `SPIRAM_MODE` choice.
    pub const fn other_symbol(self) -> &'static str {
        match self {
            PsramMode::Quad => MODE_OCT_SYMBOL,
            PsramMode::Octal => MODE_QUAD_SYMBOL,
        }
    }

    /// Lower-case name used in violation messages.
    pub const fn label(self) -> &'static str {
        match self {
            PsramMode::Quad => "quad",
            PsramMode::Octal => "octal",
        }
    }
}

/// The PSRAM-relevant values of one resolved sdkconfig stack.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedPsram {
    /// `CONFIG_SPIRAM`, or `None` when no file in the stack mentions it (a
    /// clean Kconfig default of `n`).
    pub enabled: Option<bool>,
    /// `CONFIG_SPIRAM_MODE_QUAD`, when stated.
    pub quad: Option<bool>,
    /// `CONFIG_SPIRAM_MODE_OCT`, when stated.
    pub octal: Option<bool>,
}

/// One bool assignment parsed out of a defaults file, with the line's own text
/// so a violation can quote it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Assignment {
    key: String,
    value: bool,
    raw: String,
}

/// Parse the bool assignments of the symbols this guard cares about.
///
/// Handles both spellings Kconfig writes: `CONFIG_X=y` / `CONFIG_X=n` and the
/// commented `# CONFIG_X is not set`. Kconfig's own outputs always start the
/// commented form with `# `, and both forms are accepted with or without the
/// space so a hand-written defaults line cannot evade the guard.
fn assignments(text: &str) -> Vec<Assignment> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let rest = rest.trim();
            if let Some(key) = rest.strip_suffix(" is not set") {
                out.push(Assignment {
                    key: key.trim().to_string(),
                    value: false,
                    raw: trimmed.to_string(),
                });
            }
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        let parsed = match value {
            "y" => true,
            "n" => false,
            _ => continue,
        };
        out.push(Assignment {
            key: key.to_string(),
            value: parsed,
            raw: trimmed.to_string(),
        });
    }
    out
}

/// Resolve the PSRAM symbols across `files` in order, later files and later
/// lines winning — the same resolution esp-idf-sys applies to a
/// `;`-separated `ESP_IDF_SDKCONFIG_DEFAULTS` list.
fn resolve(files: &[&str]) -> ResolvedPsram {
    let mut resolved = ResolvedPsram::default();
    for text in files {
        for assignment in assignments(text) {
            match assignment.key.as_str() {
                SPIRAM_SYMBOL => resolved.enabled = Some(assignment.value),
                MODE_QUAD_SYMBOL => resolved.quad = Some(assignment.value),
                MODE_OCT_SYMBOL => resolved.octal = Some(assignment.value),
                _ => {}
            }
        }
    }
    resolved
}

/// Every line in `text` that mentions the pre-5.x spelling, in either form.
fn legacy_lines(text: &str) -> Vec<String> {
    assignments(text)
        .into_iter()
        .filter(|a| a.key == LEGACY_SYMBOL)
        .map(|a| a.raw)
        .collect()
}

/// Read one defaults file, turning an IO error into a violation string.
fn read_defaults(repo_root: &Path, rel: &str) -> Result<String, String> {
    let path = repo_root.join(rel);
    fs::read_to_string(&path).map_err(|e| format!("could not read {}: {e}", path.display()))
}

/// The stack a board build is configured with, labelled for messages.
fn board_stack(build: &crate::board_slug::BoardBuild) -> String {
    match build.overlay {
        Some(overlay) => format!("{BASE_DEFAULTS_REL} + {OVERLAY_DIR_REL}/{overlay}"),
        None => BASE_DEFAULTS_REL.to_string(),
    }
}

/// Run the whole guard over `repo_root`, returning one string per violation.
pub fn check(repo_root: &Path) -> Vec<String> {
    let mut violations = Vec::new();

    let base = match read_defaults(repo_root, BASE_DEFAULTS_REL) {
        Ok(text) => text,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };

    // The base file is the only file every board build starts from, so PSRAM
    // enablement belongs there and must be stated as the real Kconfig symbol.
    // This is the exact line whose absence produced the link failure fixed here.
    if resolve(&[base.as_str()]).enabled != Some(true) {
        violations.push(format!(
            "{BASE_DEFAULTS_REL} does not set {SPIRAM_SYMBOL}=y, so a from-clean target \
             directory resolves `# {SPIRAM_SYMBOL} is not set` and the esp_psram component \
             is never compiled. A Heltec build then fails to link with `undefined reference \
             to esp_psram_is_initialized` / `esp_psram_get_size` (board_pins.rs's \
             psram_matches_profile); warm target dirs and a T-Deck-only \
             check-all-features.sh run cannot see it. Add `{SPIRAM_SYMBOL}=y`."
        ));
    }

    // The legacy spelling is forbidden everywhere, not just in the base: it is
    // not a Kconfig symbol under the pinned IDF, and the textual rename that
    // used to save it is exactly what silently stopped firing.
    let mut files: Vec<(String, String)> = vec![(BASE_DEFAULTS_REL.to_string(), base.clone())];
    for build in BOARD_BUILDS {
        let Some(overlay) = build.overlay else {
            continue;
        };
        let rel = format!("{OVERLAY_DIR_REL}/{overlay}");
        match read_defaults(repo_root, &rel) {
            Ok(text) => files.push((rel, text)),
            Err(e) => violations.push(e),
        }
    }
    for (rel, text) in &files {
        for line in legacy_lines(text) {
            violations.push(format!(
                "{rel} contains `{line}`: {LEGACY_SYMBOL} is NOT a Kconfig symbol under the \
                 pinned ESP-IDF v5.2.2 — it only ever worked as kconfgen's deprecated-option \
                 rename to {SPIRAM_SYMBOL}, which does not fire reliably for a from-clean \
                 target directory (the resolved sdkconfig kept `# {SPIRAM_SYMBOL} is not \
                 set` and the Heltec link failed). State `{SPIRAM_SYMBOL}=y` instead."
            ));
        }
    }

    // Per board: the resolved stack must enable PSRAM and must state the mode
    // that board's hardware actually has.
    for build in BOARD_BUILDS {
        let stack = board_stack(build);
        let overlay = build
            .overlay
            .map(|overlay| format!("{OVERLAY_DIR_REL}/{overlay}"));
        let overlay_text = match overlay.as_deref().map(|rel| read_defaults(repo_root, rel)) {
            Some(Ok(text)) => Some(text),
            Some(Err(e)) => {
                violations.push(e);
                continue;
            }
            None => None,
        };
        let mut stack_texts = vec![base.as_str()];
        if let Some(text) = overlay_text.as_deref() {
            stack_texts.push(text);
        }
        let resolved = resolve(&stack_texts);

        if resolved.enabled != Some(true) {
            violations.push(format!(
                "board build {:?}: {SPIRAM_SYMBOL} resolves to {} in {stack}, so this board's \
                 image would be built without external PSRAM (and, with board-heltec-v4's \
                 psram_matches_profile compiled in, would fail to link)",
                build.name,
                match resolved.enabled {
                    Some(false) => "n",
                    None => "the Kconfig default n",
                    Some(true) => unreachable!("guarded by the branch above"),
                }
            ));
            // The mode symbols are inert while SPIRAM is off; reporting them
            // too would bury the one violation that matters.
            continue;
        }

        if resolved.quad == Some(true) && resolved.octal == Some(true) {
            violations.push(format!(
                "board build {:?}: {stack} enables BOTH {MODE_QUAD_SYMBOL} and \
                 {MODE_OCT_SYMBOL}; Kconfig's SPIRAM_MODE is a single choice, so which mode is \
                 compiled in would depend on file order. Keep exactly {} ({:?} hardware).",
                build.name,
                build.psram.symbol(),
                build.psram
            ));
            continue;
        }

        let stated = if resolved.octal == Some(true) {
            Some(MODE_OCT_SYMBOL)
        } else if resolved.quad == Some(true) {
            Some(MODE_QUAD_SYMBOL)
        } else {
            None
        };

        match stated {
            Some(symbol) if symbol == build.psram.symbol() => {}
            Some(symbol) => violations.push(format!(
                "board build {:?}: {stack} selects {symbol}, but this board's hardware is \
                 {} PSRAM (see firmware-core's BoardProfile.psram and BOARD_BUILDS' `psram` \
                 field), so the build must select {}",
                build.name,
                build.psram.label(),
                build.psram.symbol()
            )),
            None => violations.push(format!(
                "board build {:?}: {stack} does not state {} explicitly (it would fall back to \
                 Kconfig's `default SPIRAM_MODE_QUAD`). The board's mode must be stated, not \
                 inherited from a toolchain default: add {} and unset {}",
                build.name,
                build.psram.symbol(),
                build.psram.symbol(),
                build.psram.other_symbol()
            )),
        }
    }

    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const BASE: &str =
        "CONFIG_SPIRAM=y\nCONFIG_SPIRAM_MODE_OCT=y\n# CONFIG_SPIRAM_MODE_QUAD is not set\n";
    const HELTEC_OVERLAY: &str = "CONFIG_SPIRAM_MODE_QUAD=y\n# CONFIG_SPIRAM_MODE_OCT is not set\n";
    const CARGO_TOML: &str = "[features]\nheltec-probe = []\nboard-heltec-v4 = []\n";

    fn fixture_root() -> std::path::PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "xtask-sdkconfig-psram-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("firmware")).unwrap();
        dir
    }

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
            HELTEC_OVERLAY,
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

    /// The regression this guard exists for: the base file loses the real
    /// Kconfig gate (or never had it). A warm tree would still build; the
    /// guard must fail anyway.
    #[test]
    fn base_without_spiram_is_a_violation() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.defaults"),
            format!("{LEGACY_SYMBOL}=y\nCONFIG_SPIRAM_MODE_OCT=y\n"),
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations.iter().any(|v| v.contains(BASE_DEFAULTS_REL)
                && v.contains(SPIRAM_SYMBOL)
                && v.contains("undefined reference")),
            "expected the missing-SPIRAM violation naming the link failure, got: {violations:?}"
        );
        assert!(
            violations.iter().any(|v| v.contains(LEGACY_SYMBOL)),
            "expected the legacy spelling to be rejected too, got: {violations:?}"
        );
    }

    /// The pre-fix state: the legacy spelling alone. Under a rename-aware
    /// kconfgen this usually resolves to PSRAM=y, which is why the guard
    /// rejects the spelling itself instead of evaluating its "effect".
    #[test]
    fn legacy_symbol_alone_is_a_violation_even_if_it_would_usually_be_renamed() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.heltec-v4.defaults"),
            format!("{LEGACY_SYMBOL}=y\n{HELTEC_OVERLAY}"),
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations
                .iter()
                .any(|v| v.contains("heltec-v4.defaults") && v.contains(LEGACY_SYMBOL)),
            "expected the legacy spelling in the overlay to be rejected, got: {violations:?}"
        );
    }

    /// The commented form counts as an assertion too: `# CONFIG_SPIRAM is not
    /// set` in a later file really does disable PSRAM.
    #[test]
    fn commented_not_set_in_an_overlay_disables_spiram() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.heltec-probe.defaults"),
            format!("# {SPIRAM_SYMBOL} is not set\n{HELTEC_OVERLAY}"),
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations
                .iter()
                .any(|v| v.contains("heltec-probe") && v.contains(SPIRAM_SYMBOL)),
            "expected the probe's disabled SPIRAM to be reported, got: {violations:?}"
        );
    }

    /// A board built with the other board's bus mode is the R2-vs-R8 class of
    /// hardware bug: it drives the wrong pins, not just the wrong size.
    #[test]
    fn wrong_mode_for_a_board_is_a_violation() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.heltec-v4.defaults"),
            format!("{MODE_OCT_SYMBOL}=y\n# {MODE_QUAD_SYMBOL} is not set\n"),
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations.iter().any(|v| v.contains("heltec-v4")
                && v.contains(MODE_OCT_SYMBOL)
                && v.contains("quad")),
            "expected a mode-mismatch violation for the R2 board, got: {violations:?}"
        );
    }

    /// Falling back to Kconfig's `default SPIRAM_MODE_QUAD` is not enough: the
    /// T-Deck is octal, so the mode must be stated.
    #[test]
    fn unstated_mode_is_a_violation() {
        let root = fixture_root();
        write_healthy(&root);
        fs::write(
            root.join("firmware/sdkconfig.defaults"),
            format!("{SPIRAM_SYMBOL}=y\n"),
        )
        .unwrap();

        let violations = check(&root);
        cleanup(&root);

        assert!(
            violations.iter().any(|v| v.contains("tdeck-plus")
                && v.contains(MODE_OCT_SYMBOL)
                && v.contains("does not state")),
            "expected the unstated octal mode to be reported, got: {violations:?}"
        );
    }

    #[test]
    fn later_files_win_in_the_stack() {
        let resolved = resolve(&[BASE, HELTEC_OVERLAY]);
        assert_eq!(resolved.enabled, Some(true));
        assert_eq!(resolved.quad, Some(true));
        assert_eq!(resolved.octal, Some(false));

        // And the reverse order really does lose, so the test above is not
        // vacuous.
        let resolved = resolve(&[HELTEC_OVERLAY, BASE]);
        assert_eq!(resolved.octal, Some(true));
        assert_eq!(resolved.quad, Some(false));
    }

    #[test]
    fn parser_accepts_both_kconfig_spellings() {
        let parsed = assignments(&format!(
            "{SPIRAM_SYMBOL}=y\n# {MODE_QUAD_SYMBOL} is not set\n#comment\n\n"
        ));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].key, SPIRAM_SYMBOL);
        assert!(parsed[0].value);
        assert_eq!(parsed[1].key, MODE_QUAD_SYMBOL);
        assert!(!parsed[1].value);
    }

    /// The checked-in tree must pass. This is the `cargo test` half of the
    /// guard (the `xtask` battery and CI run the same `check`).
    #[test]
    fn checks_the_real_tree() {
        let violations = check(&crate::repo_root_from_manifest_dir());
        assert!(
            violations.is_empty(),
            "checked-in sdkconfig defaults do not enable PSRAM for every board:\n{}",
            violations
                .iter()
                .map(|v| format!("  - {v}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
