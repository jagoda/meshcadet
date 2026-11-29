// SPDX-License-Identifier: GPL-3.0-only
//! Boot-time board/pin-map diagnostic formatting — `diagnostics` only.
//!
//! This module exists to make a board-seam refactor provable on real
//! hardware: every build that enables the `diagnostics` feature prints one
//! timestamp-free, deterministically ordered block describing the board's
//! active [`BoardVariant`] claim table. A human diffs two serial captures and
//! reads the `board: pinmap=<16 hex>` line to prove whether the resolved pin
//! map changed.
//!
//! The block is deliberately **plain text with a single `board: ` prefix on
//! every line** — no log-level marker, no timestamp, no pointer/debug values,
//! no hash-map iteration. The firmware shim writes it straight to the console
//! under the existing serial-TX lock, rather than through the ESP-IDF logger,
//! because the logger prepends a varying `I (<uptime>) target:` header that
//! would defeat both `diff` and `grep '^board:'` (see
//! `firmware/src/board_diag.rs`).
//!
//! The logic lives here, in the host-testable `firmware-core` crate, because
//! the detached `firmware` workspace's own `#[cfg(test)]` blocks never
//! execute — see this crate's `lib.rs` doc and `docs/adr/0005-firmware-core-
//! extraction.md`.
//!
//! # Block format (format version 1)
//!
//! ```text
//! board: begin format=1
//! board: board_id=TDeckPlus board_variant="T-Deck Plus" memory=none panel=none
//! board: fem_kind=none fem_mode=none
//! board: profile flash_mb=16 psram_size_mb=8 psram_mode=Octal fem_pa_path=false text_entry=PhysicalKeyboard
//! board: tx_dbm=none
//! board: pin=0 role=TrackballClick kind=StrapInput
//! ...
//! board: pinmap=0123456789abcdef
//! board: end pins=27
//! ```
//!
//! Pin lines are sorted by `(gpio, role key, kind key)`. The checksum is over
//! exactly that ordered sequence of `(gpio, role key, kind key)` triples —
//! see [`pinmap_checksum`] for the byte-level definition. Board identity,
//! profile, and TX facts are intentionally *not* hashed: the checksum answers
//! "did the pin map change?", while those lines answer "which board/config
//! produced it?".

use std::fmt::Write as _;

use crate::board::{
    BoardId, BoardVariant, Claim, FemKind, FemMode, Kind, PsramMode, RadioClampError,
};

/// Version of the text block below. Bump only when a consumer must not diff
/// the old and new shapes as if they were the same schema.
pub const FORMAT_VERSION: u8 = 1;

/// Prefix every line starts with. Kept as one constant so the whole block is
/// extractable with a single grep.
pub const LINE_PREFIX: &str = "board: ";

/// FNV-1a 64-bit offset basis (the standard value).
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;

/// FNV-1a 64-bit prime (the standard value).
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// A runtime FEM selection, for diagnostic formatting.
///
/// `requested_mode` is what the caller asked for; [`FemState::resolved_mode`]
/// is what [`FemMode::resolve`] actually puts in effect for `kind` (an
/// unidentified FEM always resolves to [`FemMode::Disabled`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FemState {
    pub kind: FemKind,
    pub requested_mode: FemMode,
}

impl FemState {
    /// Construct a diagnostic FEM state.
    pub const fn new(kind: FemKind, requested_mode: FemMode) -> Self {
        Self {
            kind,
            requested_mode,
        }
    }

    /// The mode actually in effect after resolving against the detected part.
    pub const fn resolved_mode(self) -> FemMode {
        self.requested_mode.resolve(self.kind)
    }
}

/// Format the complete boot diagnostic block.
///
/// `fem` is `None` for a board with no external FEM path (the T-Deck); in
/// that case the block prints `fem_kind=none fem_mode=none` and
/// `tx_dbm=none`. For a FEM-capable board, `requested_tx_dbm` is checked with
/// [`crate::board::BoardProfile::checked_radio_dbm`] and the requested vs
/// resolved/refused outcome is printed.
///
/// The returned string ends with exactly one `\n`. It is pure: no clock,
/// no allocation-dependent ordering, no hardware access.
pub fn format_boot_diagnostic(
    variant: BoardVariant,
    fem: Option<FemState>,
    requested_tx_dbm: Option<u8>,
) -> String {
    let profile = variant.profile();
    // When there is no FEM selection, use `Unknown` for table resolution:
    // it is the conservative first-boot state (all uncertain FEM lines are
    // reserved), and on a non-FEM board it is identical to the base table.
    let claims = variant.active_claims(fem.map(|state| state.kind).unwrap_or(FemKind::Unknown));
    let sorted = sorted_claims(&claims);

    let mut out = String::new();
    writeln!(out, "{LINE_PREFIX}begin format={FORMAT_VERSION}")
        .expect("writing to String cannot fail");
    writeln!(
        out,
        "{LINE_PREFIX}board_id={} board_variant=\"{}\" memory={} panel={}",
        board_id_name(variant.board_id()),
        variant,
        display_or_none(variant.memory()),
        display_or_none(variant.panel()),
    )
    .expect("writing to String cannot fail");

    match fem {
        None => writeln!(out, "{LINE_PREFIX}fem_kind=none fem_mode=none"),
        Some(state) => writeln!(
            out,
            "{LINE_PREFIX}fem_kind={} fem_mode={}",
            state.kind,
            fem_mode_name(state.resolved_mode()),
        ),
    }
    .expect("writing to String cannot fail");

    let (psram_size, psram_mode) = match profile.psram {
        Some(psram) => (psram.size_mb.to_string(), psram_mode_name(psram.mode)),
        None => ("none".to_string(), "none"),
    };
    writeln!(
        out,
        "{LINE_PREFIX}profile flash_mb={} psram_size_mb={} psram_mode={} fem_pa_path={} text_entry={}",
        profile.flash_mb,
        psram_size,
        psram_mode,
        profile.fem_pa_path_capable,
        profile.text_entry.as_str(),
    )
    .expect("writing to String cannot fail");

    match (requested_tx_dbm, fem) {
        (Some(requested), Some(state)) if profile.has_fem_pa_path() => {
            match profile.checked_radio_dbm(requested, state.kind, state.requested_mode) {
                Ok(resolved) => writeln!(
                    out,
                    "{LINE_PREFIX}tx_dbm requested={requested} resolved={resolved}"
                ),
                Err(error) => writeln!(
                    out,
                    "{LINE_PREFIX}tx_dbm requested={requested} resolved=refused reason={}",
                    clamp_error_name(error),
                ),
            }
            .expect("writing to String cannot fail");
        }
        _ => {
            writeln!(out, "{LINE_PREFIX}tx_dbm=none").expect("writing to String cannot fail");
        }
    }

    for claim in &sorted {
        writeln!(
            out,
            "{LINE_PREFIX}pin={} role={} kind={}",
            claim.gpio, claim.role, claim.kind,
        )
        .expect("writing to String cannot fail");
    }

    writeln!(out, "{LINE_PREFIX}pinmap={:016x}", checksum_sorted(&sorted))
        .expect("writing to String cannot fail");
    writeln!(out, "{LINE_PREFIX}end pins={}", sorted.len()).expect("writing to String cannot fail");

    out
}

/// Canonical sorted claim order used by both the printed lines and the hash.
fn sorted_claims(claims: &[Claim]) -> Vec<Claim> {
    let mut sorted = claims.to_vec();
    sorted.sort_by_key(|claim| (claim.gpio, claim.role.key(), kind_key(claim.kind)));
    sorted
}

/// 64-bit FNV-1a hash over the ordered `(gpio, role key, kind key)` triples.
///
/// For each claim in canonical sorted order, these four bytes are fed to
/// FNV-1a:
///
/// 1. `gpio` (u8),
/// 2. `role.key()` low byte (u16 little-endian),
/// 3. `role.key()` high byte,
/// 4. a stable [`Kind`] tag from [`kind_key`].
///
/// Input order does not matter: claims are sorted first. Changing any GPIO,
/// role, or kind changes the checksum. This is a *change detector*, not a
/// cryptographic hash; it is not used for authentication.
pub fn pinmap_checksum(claims: &[Claim]) -> u64 {
    checksum_sorted(&sorted_claims(claims))
}

fn checksum_sorted(sorted: &[Claim]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for claim in sorted {
        let role_key = claim.role.key();
        let bytes = [
            claim.gpio,
            role_key as u8,
            (role_key >> 8) as u8,
            kind_key(claim.kind),
        ];
        for byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    hash
}

/// Stable checksum-domain tag for [`Kind`]. Deliberately explicit (rather
/// than `as u8` on the enum) so adding/reordering variants cannot silently
/// change an existing pin map's checksum.
const fn kind_key(kind: Kind) -> u8 {
    match kind {
        Kind::Input => 1,
        Kind::Output => 2,
        Kind::Bidirectional => 3,
        Kind::Analog => 4,
        Kind::Reserved => 5,
        Kind::StrapInput => 6,
    }
}

/// Stable textual board id. Do not use `Debug` here: this is a diff surface.
fn board_id_name(id: BoardId) -> &'static str {
    match id {
        BoardId::TDeckPlus => "TDeckPlus",
        BoardId::HeltecV4 => "HeltecV4",
    }
}

/// Stable textual PSRAM mode.
fn psram_mode_name(mode: PsramMode) -> &'static str {
    match mode {
        PsramMode::Quad => "Quad",
        PsramMode::Octal => "Octal",
    }
}

/// Stable textual FEM mode. Do not use `Debug`: `PaBoost28`'s witness field
/// would leak a structural placeholder into the diff.
fn fem_mode_name(mode: FemMode) -> &'static str {
    match mode {
        FemMode::Disabled => "Disabled",
        FemMode::RxOnly => "RxOnly",
        FemMode::Bypass => "Bypass",
        FemMode::Pa22 => "Pa22",
        FemMode::PaBoost28(_) => "PaBoost28",
    }
}

/// Stable textual clamp-error variant.
fn clamp_error_name(error: RadioClampError) -> &'static str {
    match error {
        RadioClampError::TxDisabled { .. } => "TxDisabled",
        RadioClampError::AboveRadioMax { .. } => "AboveRadioMax",
        RadioClampError::ExceedsClamp { .. } => "ExceedsClamp",
    }
}

fn display_or_none<T: std::fmt::Display>(value: Option<T>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => "none".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{
        AntennaState, BoostSupply, MemoryVariant, PanelVariant, Role, TextEntry,
        ALL_BOARD_VARIANTS, ALL_FEM_KINDS,
    };

    fn heltec(memory: MemoryVariant, panel: PanelVariant) -> BoardVariant {
        BoardVariant::HeltecV4 { memory, panel }
    }

    fn claim(gpio: u8, role: Role, kind: Kind) -> Claim {
        Claim { gpio, role, kind }
    }

    #[test]
    fn t_deck_block_is_complete_sorted_and_checksum_pinned() {
        let text = format_boot_diagnostic(BoardVariant::TDeckPlus, None, None);
        assert!(text.ends_with('\n'));
        assert!(text.lines().all(|line| line.starts_with(LINE_PREFIX)));

        assert!(text.starts_with("board: begin format=1\n"));
        assert!(text.contains(
            "board: board_id=TDeckPlus board_variant=\"T-Deck Plus\" memory=none panel=none\n"
        ));
        assert!(text.contains("board: fem_kind=none fem_mode=none\n"));
        assert!(text.contains(
            "board: profile flash_mb=16 psram_size_mb=8 psram_mode=Octal fem_pa_path=false text_entry=PhysicalKeyboard\n"
        ));
        assert!(text.contains("board: tx_dbm=none\n"));

        let pin_lines: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("board: pin="))
            .collect();
        assert_eq!(pin_lines.len(), 27, "{text}");
        assert_eq!(
            pin_lines[0],
            "board: pin=0 role=TrackballClick kind=StrapInput"
        );
        assert_eq!(
            pin_lines[pin_lines.len() - 1],
            "board: pin=45 role=RadioDio1 kind=StrapInput"
        );

        // The documented GPIO16 LCD-reset/touch-interrupt conflict stays
        // visible as two adjacent, deterministically ordered rows.
        assert!(text.contains(
            "board: pin=16 role=LcdRst kind=Output\nboard: pin=16 role=TouchInt kind=Input\n"
        ));

        // Baseline checksum: update this ONLY when the pin map intentionally
        // changes; an accidental table edit must fail this test.
        assert!(text.contains("board: pinmap=f143f1ace524407e\n"), "{text}");
        assert!(text.ends_with("board: end pins=27\n"));
    }

    #[test]
    fn text_entry_is_printed_for_every_variant() {
        // The profile's board-family fact is what the diagnostics line states;
        // `BoardVariant::text_entry()` is the per-variant UI availability
        // (the bare Heltec OLED answers `None`). ADR-0016 D6's implementation
        // note asks for the profile line to carry it, so the audit trail on
        // the device names the capability the build was compiled with.
        for &variant in ALL_BOARD_VARIANTS {
            let text = format_boot_diagnostic(variant, None, None);
            let expected = variant.profile().text_entry.as_str();
            assert!(
                text.contains(&format!(" text_entry={expected}\n")),
                "{variant}: missing text_entry={expected}\n{text}"
            );
        }

        let tdeck = format_boot_diagnostic(BoardVariant::TDeckPlus, None, None);
        assert!(tdeck.contains("text_entry=PhysicalKeyboard"));
        let heltec = format_boot_diagnostic(
            heltec(MemoryVariant::R2, PanelVariant::TftKit),
            Some(FemState::new(FemKind::Kct8103L, FemMode::Pa22)),
            Some(9),
        );
        assert!(heltec.contains("text_entry=OnScreen"));
    }

    #[test]
    fn every_variant_and_fem_state_is_deterministic_and_sorted() {
        for &variant in ALL_BOARD_VARIANTS {
            for &kind in ALL_FEM_KINDS {
                let fem = if variant.profile().has_fem_pa_path() {
                    Some(FemState::new(kind, FemMode::Pa22))
                } else {
                    None
                };
                let first = format_boot_diagnostic(variant, fem, Some(22));
                let second = format_boot_diagnostic(variant, fem, Some(22));
                assert_eq!(first, second, "{variant} / {kind} is nondeterministic");
                assert!(first.lines().all(|line| line.starts_with(LINE_PREFIX)));

                let sorted = sorted_claims(&variant.active_claims(kind));
                let printed: Vec<(u8, u16)> = sorted
                    .iter()
                    .map(|claim| (claim.gpio, claim.role.key()))
                    .collect();
                let mut ascending = printed.clone();
                ascending.sort();
                assert_eq!(printed, ascending, "{variant} / {kind} is not sorted");

                assert!(first.contains(&format!("board: end pins={}\n", sorted.len())));
                assert_eq!(pinmap_checksum(&sorted), checksum_sorted(&sorted));
            }
        }
    }

    #[test]
    fn fem_mode_and_tx_dbm_are_the_resolved_values() {
        let gc = FemState::new(FemKind::Gc1109, FemMode::Pa22);
        let gc_text = format_boot_diagnostic(
            heltec(MemoryVariant::R2, PanelVariant::Bare),
            Some(gc),
            Some(11),
        );
        assert!(gc_text.contains("board: fem_kind=GC1109 fem_mode=Pa22\n"));
        assert!(gc_text.contains("board: tx_dbm requested=11 resolved=11\n"));

        let refused = format_boot_diagnostic(
            heltec(MemoryVariant::R2, PanelVariant::Bare),
            Some(gc),
            Some(22),
        );
        assert!(refused.contains("board: fem_kind=GC1109 fem_mode=Pa22\n"));
        assert!(
            refused.contains("board: tx_dbm requested=22 resolved=refused reason=ExceedsClamp\n")
        );

        let unknown = FemState::new(FemKind::Unknown, FemMode::Pa22);
        let unknown_text = format_boot_diagnostic(
            heltec(MemoryVariant::R8, PanelVariant::TftKit),
            Some(unknown),
            Some(0),
        );
        assert!(unknown_text.contains("board: fem_kind=Unknown fem_mode=Disabled\n"));
        assert!(
            unknown_text.contains("board: tx_dbm requested=0 resolved=refused reason=TxDisabled\n")
        );
    }

    #[test]
    fn rx_only_has_a_stable_name_and_refuses_tx() {
        let rx = FemState::new(FemKind::Kct8103L, FemMode::RxOnly);
        let text = format_boot_diagnostic(
            heltec(MemoryVariant::R2, PanelVariant::TftKit),
            Some(rx),
            Some(9),
        );
        assert!(text.contains("board: fem_kind=KCT8103L fem_mode=RxOnly\n"));
        assert!(text.contains("board: tx_dbm requested=9 resolved=refused reason=TxDisabled\n"));
    }

    #[test]
    fn boost_mode_has_a_stable_textual_name() {
        let boost = FemState::new(
            FemKind::Kct8103L,
            FemMode::pa_boost_28(BoostSupply::OneAmpPlus, AntennaState::Attached),
        );
        let text = format_boot_diagnostic(
            heltec(MemoryVariant::R8, PanelVariant::Bare),
            Some(boost),
            Some(21),
        );
        assert!(text.contains("board: fem_kind=KCT8103L fem_mode=PaBoost28\n"));
        assert!(text.contains("board: tx_dbm requested=21 resolved=21\n"));
    }

    #[test]
    fn checksum_is_order_independent_but_tracks_every_component() {
        let a = claim(1, Role::TrackballLeft, Kind::Input);
        let b = claim(2, Role::TrackballRight, Kind::Input);
        let base = pinmap_checksum(&[a, b]);
        assert_eq!(base, pinmap_checksum(&[b, a]));

        assert_ne!(
            base,
            pinmap_checksum(&[claim(3, Role::TrackballLeft, Kind::Input), b])
        );
        assert_ne!(
            base,
            pinmap_checksum(&[claim(1, Role::RadioCs, Kind::Input), b])
        );
        assert_ne!(
            base,
            pinmap_checksum(&[claim(1, Role::TrackballLeft, Kind::Output), b])
        );
    }

    #[test]
    fn checksum_is_exactly_sixteen_lowercase_hex_digits() {
        let text = format_boot_diagnostic(BoardVariant::TDeckPlus, None, None);
        let line = text
            .lines()
            .find(|line| line.starts_with("board: pinmap="))
            .expect("missing pinmap line");
        let value = line.trim_start_matches("board: pinmap=");
        assert_eq!(value.len(), 16, "{value}");
        assert!(value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    }
}
