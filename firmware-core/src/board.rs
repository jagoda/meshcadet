// SPDX-License-Identifier: GPL-3.0-only
//! Compile-time board pin claims and non-pin board facts.
//!
//! This module is deliberately pure data plus pure functions: it has no
//! `esp-idf-hal` types, no clock/GPIO access, and no firmware consumers yet.
//! Its job is to make pin misuse *unrepresentable* before the first driver is
//! ported onto the board abstraction:
//!
//! - one base claim table per [`BoardVariant`] (board + memory + panel), with
//!   FEM-revision-specific rows gated inside it by [`FemGate`];
//! - every claimed GPIO has a single [`Role`] for each reachable FEM state;
//! - a duplicate GPIO is a validation error, not a last-writer-wins detail;
//! - a boot strap is distinguishable from an ordinary input;
//! - board-owned pins are [`Kind::Reserved`], so generic code cannot claim
//!   them;
//! - an output role can never be claimed as `Reserved`/`StrapInput`.
//!
//! Validation returns **all** [`Violation`]s rather than stopping at the first
//! one, and [`BoardTable`] implements [`std::fmt::Display`] for a readable
//! dump suitable for a failing test or a future boot-log diagnostic.
//!
//! # Independent axes
//!
//! [`MemoryVariant`] (R2 quad PSRAM / R8 octal PSRAM) and [`PanelVariant`]
//! (Bare OLED / TftKit) are build-time selections. [`FemKind`]
//! (GC1109/KCT8103L/Unknown) is a **runtime** value detected through GPIO2 and
//! is deliberately not part of [`BoardVariant`]. A V4-R2 can be a V4.2
//! (GC1109) or a V4.3 (KCT8103L) board; the two axes do not imply each other.
//! `FemKind::Unknown` is the first-boot state and must keep the PA path off;
//! [`checked_radio_dbm`] refuses TX until the part is identified.
//!
//! # Conflict policy
//!
//! Some conflicts are facts about the hardware, not table mistakes. They stay
//! visible instead of being silently dropped:
//!
//! - The T-Deck Plus drives GPIO16 as LCD reset while the touch controller's
//!   interrupt is also documented there. Both roles are in the T-Deck table;
//!   the pair is declared in [`T_DECK_PLUS_KNOWN_CONFLICTS`], so
//!   [`validate_claims`] still reports the duplicate and
//!   [`BoardTable::validate`] classifies it as a documented conflict rather
//!   than a new violation.
//! - Heltec V4 Bare (SSD1306) and TFT-kit (ST7789 + CHSC6x) are separate panel
//!   variants. GPIO17/18/21 are OLED SDA/SCL/reset on Bare; on the R2 TFT kit
//!   they are LCD SCK/reset/backlight, and on the R8 TFT kit they are touch
//!   SDA/SCL/LCD reset. Neither table has an internal duplicate, and
//!   [`cross_table_collisions`] makes the panel-selection collision explicit.
//! - Heltec V4 R8 octal PSRAM electrically occupies GPIO33-37. Those pins are
//!   always `Reserved` on R8. The R8 pinout is genuinely different from R2:
//!   Vext moves to GPIO40, GNSS enable to GPIO42, GNSS reset/standby and the
//!   ADC divider enable are removed, and GPIO46 is LED/button2 instead of an
//!   R2 GNSS control. Verified against Meshtastic `master`
//!   (6d41e279f1f51bd59f687b9d441c1bf47b1594fc), MeshCore `main`
//!   (75b04ef06def54b348400cb1b138afb6749ffd4f), and Heltec's published
//!   V4-R8 pin table.
//! - The GC1109 FEM revision drives CTX from SX1262 DIO2, leaving GPIO5
//!   `Reserved`; the KCT8103L revision drives CTX from GPIO5 and takes CPS
//!   from DIO2, so GPIO46 is not a FEM line there. These rows are gated by
//!   [`FemGate`] inside one table, and validation sweeps all three
//!   [`FemKind`] states so no reachable combination can hide a duplicate.
//! - The R8 TFT kit has one source disagreement: Meshtastic uses GPIO21 as LCD
//!   reset, while MeshCore uses it as touch reset with LCD reset unconnected.
//!   Both are reset outputs; the table keeps `LcdRst` and records the
//!   ambiguity in [`HELTEC_V4_R8_TFT_KNOWN_CONFLICTS`].
//!
//! Pin numbers are cross-checked against the T-Deck firmware's existing
//! radio/GPS/battery notes and the upstream Heltec/Meshtastic/MeshCore
//! descriptions above. When two upstream sources disagree on a pin whose
//! function could damage hardware, the ambiguous pin is `Reserved` rather than
//! guessed.

use std::fmt;

use crate::ui::chsc6x::TouchTransformStage;

/// Absolute ceiling of the SX1262 radio's own PA, before any external FEM.
pub const RADIO_MAX_DBM: u8 = 22;

/// A board identity. Memory configuration and board revision are deliberately
/// separate axes: R2/R8 is the memory part fitted, not the PCB revision, and a
/// V4-R2 can be either a V4.2 (GC1109) or V4.3 (KCT8103L) board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoardId {
    /// LilyGo T-Deck Plus: ESP32-S3, 16 MB flash, 8 MB octal PSRAM.
    TDeckPlus,
    /// Heltec WiFi LoRa 32 V4 family. The memory part and panel kit are
    /// selected by [`MemoryVariant`] and [`PanelVariant`]; the FEM part is a
    /// runtime-detected [`FemKind`].
    HeltecV4,
}

/// Every board id, in table order. Useful for exhaustive host tests.
pub const ALL_BOARD_IDS: &[BoardId] = &[BoardId::TDeckPlus, BoardId::HeltecV4];

/// Heltec V4 memory configuration. This is an independent axis from the PCB
/// revision (V4.2/V4.3, which determines the FEM part) and from the panel kit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryVariant {
    /// ESP32-S3R2: 16 MB flash, 2 MB quad PSRAM.
    R2,
    /// ESP32-S3R8: 16 MB flash, 8 MB octal PSRAM. The octal bus occupies
    /// GPIO33-37.
    R8,
}

/// Every Heltec memory variant.
pub const ALL_MEMORY_VARIANTS: &[MemoryVariant] = &[MemoryVariant::R2, MemoryVariant::R8];

/// Heltec V4 display/touch kit. This is independent of memory and FEM.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelVariant {
    /// Bare SSD1306-compatible OLED.
    Bare,
    /// ST7789 LCD + CHSC6x touch kit.
    TftKit,
}

/// Every Heltec panel variant.
pub const ALL_PANEL_VARIANTS: &[PanelVariant] = &[PanelVariant::Bare, PanelVariant::TftKit];

/// How a board accepts text (ADR-0016 D6). This is a property of the fitted
/// input hardware, so it is never a runtime preference and never both at once.
///
/// It is a [`BoardProfile`] fact, not a [`BoardVariant`] axis, because it does
/// not vary independently of the board: the T-Deck has a physical keyboard in
/// every configuration, and a Heltec has none in any configuration. A panel
/// can still decide whether there is a UI to *present* that capability; see
/// [`BoardVariant::text_entry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextEntry {
    /// A physical keyboard is fitted. No on-screen keyboard is provided or
    /// linked into this build.
    PhysicalKeyboard,
    /// No physical keyboard; the UI supplies an on-screen keyboard.
    OnScreen,
}

/// Every text-entry method, in declaration order.
pub const ALL_TEXT_ENTRIES: &[TextEntry] = &[TextEntry::PhysicalKeyboard, TextEntry::OnScreen];

impl TextEntry {
    /// Stable identity for `const` comparisons and deterministic diagnostics
    /// ordering.
    pub const fn key(self) -> u8 {
        match self {
            Self::PhysicalKeyboard => 1,
            Self::OnScreen => 2,
        }
    }

    /// Stable spelling for the `board:` diagnostic block
    /// (`text_entry=PhysicalKeyboard` / `text_entry=OnScreen`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PhysicalKeyboard => "PhysicalKeyboard",
            Self::OnScreen => "OnScreen",
        }
    }
}

impl fmt::Display for TextEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ── Panel facts ──────────────────────────────────────────────────────────────
//
// ADR-0016 D2: panel geometry, rotation, colour order, inversion and backlight
// drive are per-panel facts, not T-Deck facts that a second panel inherits. The
// values below are the ones the driver in `firmware/src/ui/display.rs` applies
// to `mipidsi`; keeping them here means a panel change is a table change, not an
// edit to a driver that also serves another board.

/// Rotation applied to the controller's native framebuffer to get the logical
/// (UI) frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelRotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl PanelRotation {
    /// `true` when the rotation swaps width and height (the landscape cases),
    /// i.e. when the logical frame is `(native_height, native_width)`.
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

/// RGB channel order sent to the controller's MADCTL register.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelColorOrder {
    Rgb,
    Bgr,
}

impl PanelColorOrder {
    /// Stable spelling for probe/diagnostic output (`color_order=Rgb`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rgb => "Rgb",
            Self::Bgr => "Bgr",
        }
    }
}

/// Whether the panel needs the controller's INVON command to display true
/// colours.
///
/// This is a **measured** per-panel fact, not a preference, and the two boards
/// happen to agree: both the T-Deck's IPS ST7789V2 and the Heltec V4 TFT kit
/// require `Inverted`. The Heltec value cost a round trip to get right — see
/// [`HELTEC_V4_TFT_KIT_PANEL`] for the measurement chain and the reasoning
/// error that produced a wrong `Normal` here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelInversion {
    Normal,
    Inverted,
}

impl PanelInversion {
    /// Stable spelling for probe/diagnostic output (`inversion=Normal`).
    ///
    /// The probe prints this next to the setting it *actually drove*, so a
    /// log can never again be read as evidence about the panel while leaving
    /// the polarity the probe asked for unstated.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Inverted => "Inverted",
        }
    }
}

/// How the panel backlight is driven.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelBacklightMode {
    /// LEDC PWM duty cycle. A static GPIO level does not turn the T-Deck's
    /// boost-converter backlight on.
    Pwm,
    /// Plain GPIO on/off. PWM dimming is not proven on this panel, so the
    /// Heltec build must not pretend it can dim.
    Digital,
}

/// Per-panel facts consumed by the display driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PanelProfile {
    /// Controller-native framebuffer width, before [`Self::rotation`].
    pub native_width: u16,
    /// Controller-native framebuffer height, before [`Self::rotation`].
    pub native_height: u16,
    pub rotation: PanelRotation,
    pub color_order: PanelColorOrder,
    pub inversion: PanelInversion,
    /// Controller column offset (`mipidsi::Builder::display_offset`).
    pub offset_x: u16,
    /// Controller row offset (`mipidsi::Builder::display_offset`).
    pub offset_y: u16,
    /// Panel SPI clock, in Hz.
    pub spi_baud_hz: u32,
    pub backlight: PanelBacklightMode,
}

impl PanelProfile {
    /// Logical (post-rotation) framebuffer size.
    pub const fn logical_size(&self) -> (u16, u16) {
        if self.rotation.swaps_axes() {
            (self.native_height, self.native_width)
        } else {
            (self.native_width, self.native_height)
        }
    }
}

/// T-Deck Plus 2.8" ST7789V2. These are the values `firmware/src/ui/display.rs`
/// shipped before ADR-0016 slice (d); moving them here is a pure move.
pub const T_DECK_PLUS_PANEL: PanelProfile = PanelProfile {
    native_width: 240,
    native_height: 320,
    rotation: PanelRotation::Deg90,
    color_order: PanelColorOrder::Rgb,
    inversion: PanelInversion::Inverted,
    offset_x: 0,
    offset_y: 0,
    spi_baud_hz: 40_000_000,
    backlight: PanelBacklightMode::Pwm,
};

/// Heltec V4 TFT kit: ST7789 240x320 native, rotated to the same 320x240
/// logical frame as the T-Deck.
///
/// **Measured on the owner's V4.3 board (2026-11-26), not copied from the
/// T-Deck — but the two panels turn out to agree:**
/// - `Inverted` is required — the same setting the T-Deck uses. This is the
///   whole story, recorded as the chain rather than as the conclusion, because
///   an earlier version of this comment got it backwards:
///   1. The probe filled the panel with red/green/blue/white and it showed
///      cyan/magenta/yellow/black — an exact bitwise complement on all four
///      phases (red→cyan, green→magenta, blue→yellow, white→black).
///   2. That probe run **never called `.invert_colors(...)`**; it only set
///      `.orientation(...)`. `mipidsi`'s `Options::default()` takes
///      `ColorInversion::default()`, which is `Normal`, so the probe drove
///      **INVOFF** (`models::st7789::init` → `SetInvertMode`).
///   3. Under INVOFF this panel renders complemented. So the panel's native
///      polarity is *inverted* relative to the framebuffer, and the correct
///      setting is `Inverted` (INVON), which complements it back.
///   4. An earlier revision of this comment concluded `Normal` "because this
///      panel is the opposite of the T-Deck". That assumed the probe had run
///      with `Inverted`; the assumption was never checked, and it flipped the
///      answer. A probe which does not report its own inversion setting
///      cannot distinguish "the panel is inverted" from "we asked it to
///      invert" — which is exactly the error this comment exists to prevent.
///      `firmware-core::heltec_probe::format_panel_wiring` now prints
///      `inversion=` and `color_order=` for that reason.
/// - `ColorOrder::Rgb` is correct. A red/blue channel swap would show red as
///   blue, not as cyan; the complement relationship above is inversion, not
///   channel order, so Rgb is kept.
/// - `Rotation::Deg90` is the rotation the probe used to draw a 320x240
///   landscape frame. Touch orientation is measured in both frames by the
///   four-corner tap test (landscape `Deg270`, portrait `Deg0` — see
///   `ui::chsc6x::ui_rotation_for`).
/// - Offset 0,0: the probe drew full-screen phases with no offset window and
///   saw no edge band on this panel. Not independently measured beyond that.
/// - 40 MHz SPI3, write-only (no MISO).
/// - Digital backlight on GPIO21. The probe only ever drove it static HIGH;
///   PWM dimming is untested on this panel, so the profile says Digital.
pub const HELTEC_V4_TFT_KIT_PANEL: PanelProfile = PanelProfile {
    native_width: 240,
    native_height: 320,
    rotation: PanelRotation::Deg90,
    color_order: PanelColorOrder::Rgb,
    inversion: PanelInversion::Inverted,
    offset_x: 0,
    offset_y: 0,
    spi_baud_hz: 40_000_000,
    backlight: PanelBacklightMode::Digital,
};

/// A concrete pin-table variant: board + memory configuration + panel kit.
/// FEM revision is *not* part of this key; it is a runtime-detected value that
/// selects the applicable rows inside each table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoardVariant {
    /// LilyGo T-Deck Plus (single memory/panel configuration).
    TDeckPlus,
    /// Heltec V4 with an explicit memory part and panel kit.
    HeltecV4 {
        memory: MemoryVariant,
        panel: PanelVariant,
    },
}

/// Every board variant, in table order. Useful for exhaustive host tests.
pub const ALL_BOARD_VARIANTS: &[BoardVariant] = &[
    BoardVariant::TDeckPlus,
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R2,
        panel: PanelVariant::Bare,
    },
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R2,
        panel: PanelVariant::TftKit,
    },
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R8,
        panel: PanelVariant::Bare,
    },
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R8,
        panel: PanelVariant::TftKit,
    },
];

const T_DECK_VARIANTS: &[BoardVariant] = &[BoardVariant::TDeckPlus];
const HELTEC_V4_VARIANTS: &[BoardVariant] = &[
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R2,
        panel: PanelVariant::Bare,
    },
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R2,
        panel: PanelVariant::TftKit,
    },
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R8,
        panel: PanelVariant::Bare,
    },
    BoardVariant::HeltecV4 {
        memory: MemoryVariant::R8,
        panel: PanelVariant::TftKit,
    },
];

impl BoardId {
    /// Every pin-table variant that can exist for this board id.
    pub const fn variants(self) -> &'static [BoardVariant] {
        match self {
            Self::TDeckPlus => T_DECK_VARIANTS,
            Self::HeltecV4 => HELTEC_V4_VARIANTS,
        }
    }

    /// The static board slug this board's firmware image carries in
    /// `esp_app_desc.version`, and reports in `FRAME_RSP_DEVICE_INFO`
    /// (`firmware_core::device_info`).
    ///
    /// ONE SOURCE OF TRUTH for both answers: the descriptor value itself comes
    /// from the board's sdkconfig overlay (`xtask::board_slug`), and
    /// `xtask`'s `board_id_slugs_match_the_board_build_matrix` test ties that
    /// matrix to THIS function — so the image the web flasher inspects and the
    /// board the provisioner queries cannot name the same board differently.
    /// A board added here without a matrix entry (or the reverse) fails that
    /// test.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::TDeckPlus => "tdeck-plus",
            Self::HeltecV4 => "heltec-v4",
        }
    }
}

impl MemoryVariant {
    /// Non-pin memory facts for this memory part.
    pub const fn profile(self) -> &'static BoardProfile {
        match self {
            Self::R2 => &HELTEC_V4_R2_PROFILE,
            Self::R8 => &HELTEC_V4_R8_PROFILE,
        }
    }
}

impl fmt::Display for BoardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::TDeckPlus => "T-Deck Plus",
            Self::HeltecV4 => "Heltec V4",
        };
        f.write_str(name)
    }
}

impl fmt::Display for MemoryVariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::R2 => "R2",
            Self::R8 => "R8",
        })
    }
}

impl fmt::Display for PanelVariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bare => "Bare",
            Self::TftKit => "TftKit",
        })
    }
}

impl BoardVariant {
    /// The board id this variant belongs to.
    pub const fn board_id(self) -> BoardId {
        match self {
            Self::TDeckPlus => BoardId::TDeckPlus,
            Self::HeltecV4 { .. } => BoardId::HeltecV4,
        }
    }

    /// The Heltec memory part, or `None` for the T-Deck.
    pub const fn memory(self) -> Option<MemoryVariant> {
        match self {
            Self::TDeckPlus => None,
            Self::HeltecV4 { memory, .. } => Some(memory),
        }
    }

    /// Whether the expansion kit's buzzer is fitted — i.e. whether this
    /// firmware build may drive [`Role::Buzzer`].
    ///
    /// The part is a **kit accessory**, not a part on the bare board (see
    /// [`Role::Buzzer`]): it snaps into one of the expansion box's rear bays and
    /// reaches the ESP32 over the kit's B2B bus. The bare-panel variant has no
    /// such bus, so GPIO6 there is a header pin with an owner-chosen load and
    /// must stay undriven. `TftKit` therefore answers `true` and `Bare`
    /// `false`; the T-Deck has no such role at all (its audio is I2S) and also
    /// answers `false`.
    ///
    /// This is the single answer to "may we drive it" — `firmware`'s
    /// `board_pins::BUZZER_FITTED` is this function's only caller, and
    /// `ui::heltec_buzzer` never constructs its sink otherwise.
    pub const fn buzzer_fitted(self) -> bool {
        matches!(self.panel(), Some(PanelVariant::TftKit))
    }

    /// The Heltec panel kit, or `None` for the T-Deck.
    pub const fn panel(self) -> Option<PanelVariant> {
        match self {
            Self::TDeckPlus => None,
            Self::HeltecV4 { panel, .. } => Some(panel),
        }
    }

    /// The display-panel facts for this variant, or `None` when the panel is
    /// not the 320x240 ST7789 UI target (the bare Heltec OLED).
    pub const fn panel_profile(self) -> Option<&'static PanelProfile> {
        match self {
            Self::TDeckPlus => Some(&T_DECK_PLUS_PANEL),
            Self::HeltecV4 {
                panel: PanelVariant::TftKit,
                ..
            } => Some(&HELTEC_V4_TFT_KIT_PANEL),
            Self::HeltecV4 {
                panel: PanelVariant::Bare,
                ..
            } => None,
        }
    }

    /// The text-entry method this variant can actually present, or `None`
    /// when it has no text-entry surface at all.
    ///
    /// [`BoardProfile::text_entry`] records the board family's input hardware
    /// (the T-Deck has a physical keyboard; a Heltec has none and uses the
    /// on-screen one). The bare Heltec OLED has no Slint UI, so there is
    /// nowhere to draw that on-screen keyboard and no screen that needs text;
    /// it answers `None` rather than claiming an input path it cannot offer.
    /// Every other variant returns its profile's declaration, so a change to
    /// the profile is what the firmware's compile-time check sees — the method
    /// cannot quietly disagree with the field. ADR-0016 D6's three-row table
    /// is exactly these answers.
    pub const fn text_entry(self) -> Option<TextEntry> {
        match self {
            Self::HeltecV4 {
                panel: PanelVariant::Bare,
                ..
            } => None,
            Self::TDeckPlus
            | Self::HeltecV4 {
                panel: PanelVariant::TftKit,
                ..
            } => Some(self.profile().text_entry),
        }
    }

    /// Non-pin facts for this variant.
    pub const fn profile(self) -> &'static BoardProfile {
        match self {
            Self::TDeckPlus => &T_DECK_PLUS_PROFILE,
            Self::HeltecV4 { memory, .. } => memory.profile(),
        }
    }

    /// The authoritative claim table for this variant.
    pub const fn table(self) -> &'static BoardTable {
        match self {
            Self::TDeckPlus => &T_DECK_PLUS_TABLE,
            Self::HeltecV4 {
                memory: MemoryVariant::R2,
                panel: PanelVariant::Bare,
            } => &HELTEC_V4_R2_BARE_TABLE,
            Self::HeltecV4 {
                memory: MemoryVariant::R2,
                panel: PanelVariant::TftKit,
            } => &HELTEC_V4_R2_TFT_KIT_TABLE,
            Self::HeltecV4 {
                memory: MemoryVariant::R8,
                panel: PanelVariant::Bare,
            } => &HELTEC_V4_R8_BARE_TABLE,
            Self::HeltecV4 {
                memory: MemoryVariant::R8,
                panel: PanelVariant::TftKit,
            } => &HELTEC_V4_R8_TFT_KIT_TABLE,
        }
    }

    /// Shorthand for `self.table().claims`.
    pub const fn claims(self) -> &'static [Claim] {
        self.table().claims
    }

    /// Claims active for this variant and runtime-detected FEM kind.
    pub fn claims_for(self, fem: FemKind) -> impl Iterator<Item = &'static Claim> {
        self.table().claims_for(fem)
    }

    /// Which stage of the touch pipeline applies this board's raw→logical
    /// coordinate transform — **the board fact that keeps the transform from
    /// being applied twice**.
    ///
    /// The UI dispatch stage must transform a `TouchEvent` point at most once,
    /// and this value says whose job it is (see [`TouchTransformStage`] for
    /// the two stages, why both exist, and what composing them does):
    ///
    /// - [`TouchTransformStage::Platform`] — the T-Deck Plus. Its GT911
    ///   reports native portrait coordinates, so `dispatch_touch` has always
    ///   mapped them, on hardware-verified behaviour that is deliberately
    ///   preserved unchanged.
    /// - [`TouchTransformStage::Driver`] — the Heltec V4. Its CHSC6x driver
    ///   applies [`crate::ui::chsc6x::Chsc6xTransform`] before the
    ///   `TouchEvent` exists, so the dispatch stage must only clamp.
    ///
    /// The bare Heltec OLED variant has no touch controller at all; it answers
    /// the Heltec family's value so the two Heltec rows cannot silently
    /// diverge, and nothing reads it on that path.
    pub const fn touch_transform_stage(self) -> TouchTransformStage {
        match self {
            Self::TDeckPlus => TouchTransformStage::Platform,
            Self::HeltecV4 { .. } => TouchTransformStage::Driver,
        }
    }

    /// Materialised active claim list for a runtime-detected FEM kind.
    pub fn active_claims(self, fem: FemKind) -> Vec<Claim> {
        self.table().active_claims(fem)
    }

    /// The GPIO claimed by `role` on this variant under `fem`, if any.
    pub const fn gpio_for(self, role: Role, fem: FemKind) -> Option<u8> {
        role_gpio_for(self.table(), role, fem)
    }

    /// Validate every reachable FEM combination for this variant.
    pub fn validate(self) -> ValidationReport {
        self.table().validate()
    }
}

impl fmt::Display for BoardVariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TDeckPlus => f.write_str("T-Deck Plus"),
            Self::HeltecV4 { memory, panel } => write!(f, "Heltec V4 {memory} {panel}"),
        }
    }
}

/// One peripheral line (or a board-reserved pin) in a claim table.
///
/// `Role` carries no direction of its own; [`Role::is_output`] records the
/// roles that are unambiguously driven by the ESP32-S3. That lets validation
/// reject an output role mislabelled as a strap or a board-owned pin without
/// forcing every genuinely bidirectional line into an arbitrary direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// Master peripheral power rail (T-Deck `BOARD_POWERON`).
    BoardPowerOn,
    RadioSck,
    RadioMosi,
    RadioMiso,
    RadioCs,
    RadioRst,
    RadioBusy,
    RadioDio1,
    LcdSck,
    LcdMosi,
    /// LCD MISO. Only the R8 TFT kit wires this (GPIO45); the R2 TFT kit
    /// leaves MISO disconnected and the T-Deck shares the radio's MISO.
    LcdMiso,
    LcdCs,
    LcdDc,
    LcdRst,
    LcdBacklight,
    /// SSD1306 OLED I2C data (bare Heltec variants).
    OledSda,
    /// SSD1306 OLED I2C clock (bare Heltec variants).
    OledScl,
    /// SSD1306 OLED reset (bare Heltec variants).
    OledRst,
    TouchSda,
    TouchScl,
    /// Touch interrupt. On the Heltec TFT kit this is GPIO45 (also an S3 boot
    /// strap) and is documented upstream as unused (`-1`), but the line is
    /// physically wired, so it stays an explicit `StrapInput` claim.
    TouchInt,
    TouchRst,
    /// FEM low-dropout regulator enable.
    FemLdo,
    /// FEM chip-select/data enable (CSD).
    FemCsd,
    /// FEM power-select/control line (CPS). On the GC1109 revision this is
    /// GPIO46 and is a boot strap; on KCT8103L it is driven by DIO2 and has
    /// no ESP32 GPIO claim.
    FemCps,
    /// FEM TX/RX control line (CTX).
    FemCtx,
    /// External-rail enable (Heltec Vext, active low).
    VextEn,
    /// Battery ADC divider enable.
    AdcCtrl,
    GnssEn,
    GnssRst,
    GnssTx,
    GnssRx,
    GnssStandby,
    GnssPps,
    BatteryAdc,
    I2cSda,
    I2cScl,
    KeyboardInt,
    TrackballUp,
    TrackballDown,
    TrackballLeft,
    TrackballRight,
    TrackballClick,
    I2sBck,
    I2sWs,
    I2sDout,
    UsbDp,
    UsbDm,
    /// User/BOOT button (GPIO0 on the Heltec boards).
    ButtonUser,
    /// Secondary/kit button (Heltec kit key).
    ButtonAux,
    /// Discrete status/TX LED. On the R2 Bare board this is GPIO35; on the R8
    /// Bare board it moves to GPIO46 because GPIO35 is inside the octal-PSRAM
    /// range.
    StatusLed,
    /// The expansion kit's buzzer line.
    ///
    /// **Kit hardware, not a part on the bare board.** Heltec's kit carries
    /// this line on its B2B expansion bus to the buzzer module that snaps into
    /// one of the rear slots (a *passive piezo*: ~4 kHz resonance, 12 000 pF
    /// element capacitance, ≤ 5 mA at 3 V — see
    /// `firmware/src/ui/heltec_buzzer.rs` for the full identification and the
    /// citations). It is GPIO6 on the R2 kit tables (the V1 expansion kit) and
    /// GPIO4 on the R8 TFT kit; the R8 Bare table has no such row.
    ///
    /// The R2 **Bare** table keeps the GPIO6 row because the non-touch
    /// expansion board exposes the same buzzer line (Heltec's kit guide tells
    /// those owners to set the buzzer pin to pin 6 by hand), so the pin is
    /// still spoken for on that variant. Whether the *firmware* may drive it is
    /// a separate, stricter question: `board_pins::BUZZER_FITTED` only allows
    /// it for a `PanelVariant::TftKit` variant, so a genuinely bare board never
    /// drives a pin whose load is unknown.
    Buzzer,
    /// A GPIO owned by the board with no firmware-visible peripheral role.
    /// The payload is the GPIO itself, so role lookup remains unambiguous
    /// even when a board reserves several pins.
    BoardReserved(u8),
}

impl Role {
    /// Direction-independent identity used by the `const` lookup helper.
    /// `PartialEq` cannot be used in a `const fn`, so each role gets a stable
    /// key; board-reserved roles key off their GPIO.
    pub const fn key(self) -> u16 {
        match self {
            Self::BoardPowerOn => 1,
            Self::RadioSck => 2,
            Self::RadioMosi => 3,
            Self::RadioMiso => 4,
            Self::RadioCs => 5,
            Self::RadioRst => 6,
            Self::RadioBusy => 7,
            Self::RadioDio1 => 8,
            Self::LcdSck => 9,
            Self::LcdMosi => 10,
            Self::LcdCs => 11,
            Self::LcdDc => 12,
            Self::LcdRst => 13,
            Self::LcdBacklight => 14,
            Self::OledSda => 15,
            Self::OledScl => 16,
            Self::OledRst => 17,
            Self::TouchSda => 18,
            Self::TouchScl => 19,
            Self::TouchInt => 20,
            Self::TouchRst => 21,
            Self::FemLdo => 22,
            Self::FemCsd => 23,
            Self::FemCps => 24,
            Self::FemCtx => 25,
            Self::VextEn => 26,
            Self::AdcCtrl => 27,
            Self::GnssEn => 28,
            Self::GnssRst => 29,
            Self::GnssTx => 30,
            Self::GnssRx => 31,
            Self::GnssStandby => 32,
            Self::GnssPps => 33,
            Self::BatteryAdc => 34,
            Self::I2cSda => 35,
            Self::I2cScl => 36,
            Self::KeyboardInt => 37,
            Self::TrackballUp => 38,
            Self::TrackballDown => 39,
            Self::TrackballLeft => 40,
            Self::TrackballRight => 41,
            Self::TrackballClick => 42,
            Self::I2sBck => 43,
            Self::I2sWs => 44,
            Self::I2sDout => 45,
            Self::UsbDp => 46,
            Self::UsbDm => 47,
            Self::ButtonUser => 48,
            Self::ButtonAux => 49,
            Self::Buzzer => 50,
            Self::LcdMiso => 51,
            Self::StatusLed => 52,
            Self::BoardReserved(gpio) => 0x100 + gpio as u16,
        }
    }

    /// `true` when this role is, by definition, driven by the ESP32-S3.
    /// Genuinely bidirectional bus lines (I2C/USB) and inputs are `false`.
    pub const fn is_output(self) -> bool {
        matches!(
            self,
            Self::BoardPowerOn
                | Self::RadioSck
                | Self::RadioMosi
                | Self::RadioCs
                | Self::RadioRst
                | Self::LcdSck
                | Self::LcdMosi
                | Self::LcdCs
                | Self::LcdDc
                | Self::LcdRst
                | Self::LcdBacklight
                | Self::OledRst
                | Self::TouchRst
                | Self::FemLdo
                | Self::FemCsd
                | Self::FemCtx
                | Self::VextEn
                | Self::AdcCtrl
                | Self::GnssEn
                | Self::GnssRst
                | Self::GnssTx
                | Self::GnssStandby
                | Self::I2sBck
                | Self::I2sWs
                | Self::I2sDout
                | Self::StatusLed
                | Self::Buzzer
        )
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::BoardPowerOn => "BoardPowerOn",
            Self::RadioSck => "RadioSck",
            Self::RadioMosi => "RadioMosi",
            Self::RadioMiso => "RadioMiso",
            Self::RadioCs => "RadioCs",
            Self::RadioRst => "RadioRst",
            Self::RadioBusy => "RadioBusy",
            Self::RadioDio1 => "RadioDio1",
            Self::LcdSck => "LcdSck",
            Self::LcdMosi => "LcdMosi",
            Self::LcdMiso => "LcdMiso",
            Self::LcdCs => "LcdCs",
            Self::LcdDc => "LcdDc",
            Self::LcdRst => "LcdRst",
            Self::LcdBacklight => "LcdBacklight",
            Self::OledSda => "OledSda",
            Self::OledScl => "OledScl",
            Self::OledRst => "OledRst",
            Self::TouchSda => "TouchSda",
            Self::TouchScl => "TouchScl",
            Self::TouchInt => "TouchInt",
            Self::TouchRst => "TouchRst",
            Self::FemLdo => "FemLdo",
            Self::FemCsd => "FemCsd",
            Self::FemCps => "FemCps",
            Self::FemCtx => "FemCtx",
            Self::VextEn => "VextEn",
            Self::AdcCtrl => "AdcCtrl",
            Self::GnssEn => "GnssEn",
            Self::GnssRst => "GnssRst",
            Self::GnssTx => "GnssTx",
            Self::GnssRx => "GnssRx",
            Self::GnssStandby => "GnssStandby",
            Self::GnssPps => "GnssPps",
            Self::BatteryAdc => "BatteryAdc",
            Self::I2cSda => "I2cSda",
            Self::I2cScl => "I2cScl",
            Self::KeyboardInt => "KeyboardInt",
            Self::TrackballUp => "TrackballUp",
            Self::TrackballDown => "TrackballDown",
            Self::TrackballLeft => "TrackballLeft",
            Self::TrackballRight => "TrackballRight",
            Self::TrackballClick => "TrackballClick",
            Self::I2sBck => "I2sBck",
            Self::I2sWs => "I2sWs",
            Self::I2sDout => "I2sDout",
            Self::UsbDp => "UsbDp",
            Self::UsbDm => "UsbDm",
            Self::ButtonUser => "ButtonUser",
            Self::ButtonAux => "ButtonAux",
            Self::StatusLed => "StatusLed",
            Self::Buzzer => "Buzzer",
            Self::BoardReserved(gpio) => return write!(f, "BoardReserved({gpio})"),
        };
        f.write_str(name)
    }
}

/// Electrical role of a claimed pin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// ESP32 input only.
    Input,
    /// ESP32 output only.
    Output,
    /// Bus line that can change direction (I2C, USB data).
    Bidirectional,
    /// ADC input.
    Analog,
    /// Board-owned. Firmware must not touch it; generic code must not claim
    /// it.
    Reserved,
    /// Input that is also an ESP32-S3 boot strap. It can be read, but driving
    /// or repurposing it during boot is hazardous.
    StrapInput,
}

impl Kind {
    /// `true` for the two kinds an output role must never use.
    pub const fn is_restricted_for_output(self) -> bool {
        matches!(self, Self::Reserved | Self::StrapInput)
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Input => "Input",
            Self::Output => "Output",
            Self::Bidirectional => "Bidirectional",
            Self::Analog => "Analog",
            Self::Reserved => "Reserved",
            Self::StrapInput => "StrapInput",
        };
        f.write_str(name)
    }
}

/// One line in a board's pin table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Claim {
    /// ESP32-S3 GPIO number.
    pub gpio: u8,
    /// Firmware-visible peripheral role, or [`Role::BoardReserved`].
    pub role: Role,
    /// Electrical role of the pin.
    pub kind: Kind,
}

/// Runtime-detected FEM kind. The part is identified through GPIO2/FEM
/// probing, not selected at build time. `Unknown` is a first-class state: it
/// is what a board reports on first boot before probing has run, and it must
/// never enable a PA path.
///
/// The PA gains recorded here (11 dB GC1109, 13 dB KCT8103L) are not cited to a
/// datasheet in this tree. The ~22 dBm antenna output they imply has **not**
/// been bench-measured on this unit. They are used to derive a safe radio
/// drive and a clamp, not as a measured-output claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FemKind {
    /// GC1109 / Heltec V4.2 FEM. Adds 11 dB in the PA path (a gain figure not
    /// cited to a datasheet in this tree).
    Gc1109,
    /// KCT8103L / Heltec V4.3 FEM. Adds 13 dB in the PA path (a gain figure not
    /// cited to a datasheet in this tree; the resulting ~22 dBm antenna output
    /// is not bench-measured).
    Kct8103L,
    /// Not detected yet. Treated as "PA path forbidden" everywhere.
    Unknown,
}

/// Every runtime FEM state, including the boot-time unknown state.
pub const ALL_FEM_KINDS: &[FemKind] = &[FemKind::Gc1109, FemKind::Kct8103L, FemKind::Unknown];

impl FemKind {
    /// Stable identity for `const` comparisons.
    pub const fn key(self) -> u8 {
        match self {
            Self::Gc1109 => 1,
            Self::Kct8103L => 2,
            Self::Unknown => 3,
        }
    }

    /// `true` for a FEM part that has been positively identified.
    pub const fn is_known(self) -> bool {
        !matches!(self, Self::Unknown)
    }

    /// Board-side PA gain in dB, or `None` for an unknown part.
    pub const fn gain_db(self) -> Option<u8> {
        match self {
            Self::Gc1109 => Some(11),
            Self::Kct8103L => Some(13),
            Self::Unknown => None,
        }
    }

    /// Safe radio input for the 22 dBm PA mode (`22 - gain`).
    pub const fn pa22_clamp_dbm(self) -> Option<u8> {
        match self.gain_db() {
            Some(gain) => Some(RADIO_MAX_DBM - gain),
            None => None,
        }
    }

    /// Radio input used for the opt-in 28 dBm boost mode. This is a per-FEM
    /// value, not `22 - gain`: the PA compresses at high input, so the boost
    /// path cannot be derived from the small-signal gain. 21 dBm is the
    /// measured GC1109 point (21 dBm in -> ~28 dBm out, Meshtastic
    /// `heltec_v4/variant.h`); the KCT8103L value is kept at the same
    /// conservative ceiling because no comparable measured curve is published.
    pub const fn pa_boost_28_radio_dbm(self) -> Option<u8> {
        match self {
            Self::Gc1109 | Self::Kct8103L => Some(21),
            Self::Unknown => None,
        }
    }
}

impl fmt::Display for FemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Gc1109 => "GC1109",
            Self::Kct8103L => "KCT8103L",
            Self::Unknown => "Unknown",
        })
    }
}

/// FEM TX mode. The clamp depends on the mode, not only on the detected part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FemMode {
    /// FEM deliberately disabled. TX is refused entirely, including 0 dBm.
    Disabled,
    /// FEM powered for the receive LNA only. The PA path is never keyed and
    /// TX is refused exactly as in [`FemMode::Disabled`]. This is the mode a
    /// receive-only bring-up uses: VFEM and CSD are asserted, CTX is held low,
    /// and DIO2 may toggle the radio's own TX/RX path select without the PA
    /// ever being enabled. It exists as a separate variant so the log and the
    /// board model can distinguish "FEM intentionally off" from "FEM on, LNA
    /// only, PA forbidden".
    RxOnly,
    /// FEM powered but the PA is bypassed. Up to 22 dBm is allowed, with
    /// roughly 1 dB of path loss.
    Bypass,
    /// 22 dBm PA mode. Clamp is `22 - gain`: 11 dBm GC1109, 9 dBm KCT8103L.
    Pa22,
    /// Opt-in 28 dBm boost mode. The payload is a witness that can only be
    /// obtained through [`FemMode::pa_boost_28`] with explicit 1 A+ supply and
    /// antenna assertions.
    PaBoost28(Boost28Authorization),
}

/// Proof that the caller explicitly asserted the two prerequisites for the
/// 28 dBm boost path. Its private field makes the value impossible to
/// construct outside this module without going through
/// [`FemMode::pa_boost_28`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Boost28Authorization {
    _private: (),
}

/// Explicit assertion that the supply can deliver at least 1 A.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoostSupply {
    OneAmpPlus,
}

/// Explicit assertion that an antenna is attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AntennaState {
    Attached,
}

impl FemMode {
    /// Construct the opt-in 28 dBm boost mode. Both prerequisites are
    /// argument-level witnesses, so this state cannot be reached accidentally
    /// by passing a bare enum around.
    pub const fn pa_boost_28(supply: BoostSupply, antenna: AntennaState) -> Self {
        match (supply, antenna) {
            (BoostSupply::OneAmpPlus, AntennaState::Attached) => {
                Self::PaBoost28(Boost28Authorization { _private: () })
            }
        }
    }

    /// Resolve this requested mode against the detected FEM kind. Unknown
    /// always resolves to [`FemMode::Disabled`].
    pub const fn resolve(self, kind: FemKind) -> Self {
        match kind {
            FemKind::Unknown => Self::Disabled,
            FemKind::Gc1109 | FemKind::Kct8103L => self,
        }
    }

    /// `true` when the mode has been forced off (or is explicitly Disabled).
    pub const fn is_disabled(self) -> bool {
        matches!(self, Self::Disabled)
    }

    /// `true` when this mode may key the PA / transmit at all.
    pub const fn is_tx_capable(self) -> bool {
        matches!(self, Self::Bypass | Self::Pa22 | Self::PaBoost28(_))
    }

    /// `true` for the RX-only bring-up mode (LNA on, PA path forbidden).
    pub const fn is_rx_only(self) -> bool {
        matches!(self, Self::RxOnly)
    }

    /// `true` for the opt-in boost path.
    pub const fn is_pa_boost_28(self) -> bool {
        matches!(self, Self::PaBoost28(_))
    }
}

/// Result of a `FemGate` test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FemGate {
    /// This conditional claim is active only for the named FEM kind.
    Only(FemKind),
}

impl FemGate {
    /// Whether this gate admits `fem`.
    pub const fn matches(self, fem: FemKind) -> bool {
        match self {
            Self::Only(gate) => gate.key() == fem.key(),
        }
    }
}

impl fmt::Display for FemGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Only(kind) => write!(f, "only {kind}"),
        }
    }
}

/// A claim that is present only for one runtime-detected FEM kind. These live
/// beside the always-present base claims in one [`BoardTable`], so the FEM
/// revision split does not duplicate whole tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FemClaim {
    pub claim: Claim,
    pub gate: FemGate,
}

/// The first duplicate GPIO pair in a flat claim slice, for `const` checks.
///
/// This deliberately finds *any* duplicate, including a declared hardware
/// conflict. [`BoardTable::validate`] is the higher-level API that sweeps
/// every FEM combination and separates declared conflicts from real
/// violations.
pub const fn find_duplicate_gpio(claims: &[Claim]) -> Option<(u8, Role, Role)> {
    let mut i = 0;
    while i < claims.len() {
        let mut j = i + 1;
        while j < claims.len() {
            if claims[i].gpio == claims[j].gpio {
                return Some((claims[i].gpio, claims[i].role, claims[j].role));
            }
            j += 1;
        }
        i += 1;
    }
    None
}

/// `const` duplicate-GPIO check across a table's base claims plus the claims
/// gated in for one FEM kind.
pub const fn find_duplicate_gpio_for(table: &BoardTable, fem: FemKind) -> Option<(u8, Role, Role)> {
    let base = table.claims;
    let mut i = 0;
    while i < base.len() {
        let mut j = i + 1;
        while j < base.len() {
            if base[i].gpio == base[j].gpio {
                return Some((base[i].gpio, base[i].role, base[j].role));
            }
            j += 1;
        }
        i += 1;
    }

    let mut b = 0;
    while b < base.len() {
        let mut f = 0;
        while f < table.fem_claims.len() {
            if table.fem_claims[f].gate.matches(fem)
                && base[b].gpio == table.fem_claims[f].claim.gpio
            {
                return Some((base[b].gpio, base[b].role, table.fem_claims[f].claim.role));
            }
            f += 1;
        }
        b += 1;
    }

    let mut i = 0;
    while i < table.fem_claims.len() {
        let mut j = i + 1;
        while j < table.fem_claims.len() {
            if table.fem_claims[i].gate.matches(fem)
                && table.fem_claims[j].gate.matches(fem)
                && table.fem_claims[i].claim.gpio == table.fem_claims[j].claim.gpio
            {
                return Some((
                    table.fem_claims[i].claim.gpio,
                    table.fem_claims[i].claim.role,
                    table.fem_claims[j].claim.role,
                ));
            }
            j += 1;
        }
        i += 1;
    }

    None
}

/// `true` when an output role is mislabelled as a strap or board-owned pin.
pub const fn output_kind_violation(claim: &Claim) -> bool {
    claim.role.is_output() && claim.kind.is_restricted_for_output()
}

/// `const` role-to-GPIO lookup within one flat claim slice.
pub const fn role_gpio(claims: &[Claim], role: Role) -> Option<u8> {
    let target = role.key();
    let mut i = 0;
    while i < claims.len() {
        if claims[i].role.key() == target {
            return Some(claims[i].gpio);
        }
        i += 1;
    }
    None
}

/// `const` role-to-GPIO lookup for one FEM combination of a table.
pub const fn role_gpio_for(table: &BoardTable, role: Role, fem: FemKind) -> Option<u8> {
    let target = role.key();
    let mut i = 0;
    while i < table.claims.len() {
        if table.claims[i].role.key() == target {
            return Some(table.claims[i].gpio);
        }
        i += 1;
    }
    let mut i = 0;
    while i < table.fem_claims.len() {
        let conditional = &table.fem_claims[i];
        if conditional.gate.matches(fem) && conditional.claim.role.key() == target {
            return Some(conditional.claim.gpio);
        }
        i += 1;
    }
    None
}

/// All claims in a flat slice on `gpio`, including board-reserved rows.
pub fn claims_on_gpio(claims: &[Claim], gpio: u8) -> impl Iterator<Item = &Claim> {
    claims.iter().filter(move |claim| claim.gpio == gpio)
}

/// A known hardware conflict or source ambiguity. For a duplicate-GPIO pair,
/// [`validate_claims`] still reports it and [`BoardTable::validate`] moves it
/// into the combination's `documented_conflicts`; other entries are printed
/// as notes by the table dump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownConflict {
    pub gpio: u8,
    pub roles: [Role; 2],
    pub reason: &'static str,
}

impl KnownConflict {
    /// Whether `violation` is this exact duplicate-GPIO pair.
    pub fn matches(&self, violation: &Violation) -> bool {
        let Violation::DuplicateGpio {
            gpio,
            first,
            second,
        } = violation
        else {
            return false;
        };
        *gpio == self.gpio
            && ((*first == self.roles[0] && *second == self.roles[1])
                || (*first == self.roles[1] && *second == self.roles[0]))
    }
}

/// One invalid table fact. Validation collects every violation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// Two roles claim the same GPIO.
    DuplicateGpio { gpio: u8, first: Role, second: Role },
    /// An output role was claimed as `Reserved` or `StrapInput`.
    OutputRoleRestrictedKind { gpio: u8, role: Role, kind: Kind },
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateGpio {
                gpio,
                first,
                second,
            } => write!(f, "GPIO{gpio} is claimed by both {first} and {second}"),
            Self::OutputRoleRestrictedKind { gpio, role, kind } => write!(
                f,
                "GPIO{gpio} role {role} is an output but is claimed as {kind}"
            ),
        }
    }
}

/// Validation result for one runtime FEM combination.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FemValidation {
    pub fem: FemKind,
    pub active_claim_count: usize,
    pub violations: Vec<Violation>,
    pub documented_conflicts: Vec<Violation>,
}

/// Complete validation output for one table: a sweep over every reachable
/// FEM state, including the boot-time `Unknown` state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationReport {
    pub variant: BoardVariant,
    pub combinations: Vec<FemValidation>,
}

impl ValidationReport {
    /// `true` when no new (undocumented) violation was found in any FEM
    /// combination.
    pub fn is_ok(&self) -> bool {
        self.combinations
            .iter()
            .all(|combination| combination.violations.is_empty())
    }

    /// Every new violation, across all FEM combinations.
    pub fn violations(&self) -> impl Iterator<Item = &Violation> {
        self.combinations
            .iter()
            .flat_map(|combination| combination.violations.iter())
    }

    /// Every documented hardware conflict, across all FEM combinations.
    pub fn documented_conflicts(&self) -> impl Iterator<Item = &Violation> {
        self.combinations
            .iter()
            .flat_map(|combination| combination.documented_conflicts.iter())
    }

    /// Validation for one specific FEM kind.
    pub fn for_fem(&self, fem: FemKind) -> Option<&FemValidation> {
        self.combinations
            .iter()
            .find(|combination| combination.fem == fem)
    }
}

/// Validate a raw flat claim slice, returning **all** violations in table
/// order: every duplicate-GPIO pair, then every output-kind misuse.
pub fn validate_claims(claims: &[Claim]) -> Vec<Violation> {
    let mut violations = Vec::new();

    for (i, first) in claims.iter().enumerate() {
        for second in &claims[i + 1..] {
            if first.gpio == second.gpio {
                violations.push(Violation::DuplicateGpio {
                    gpio: first.gpio,
                    first: first.role,
                    second: second.role,
                });
            }
        }
    }

    for claim in claims {
        if output_kind_violation(claim) {
            violations.push(Violation::OutputRoleRestrictedKind {
                gpio: claim.gpio,
                role: claim.role,
                kind: claim.kind,
            });
        }
    }

    violations
}

/// Validate one table for one FEM kind, leaving only genuinely new
/// violations in [`FemValidation::violations`].
pub fn validate_table_for(table: &BoardTable, fem: FemKind) -> FemValidation {
    let active = table.active_claims(fem);
    let (documented_conflicts, violations) =
        validate_claims(&active).into_iter().partition(|violation| {
            table
                .known_conflicts
                .iter()
                .any(|known| known.matches(violation))
        });
    FemValidation {
        fem,
        active_claim_count: active.len(),
        violations,
        documented_conflicts,
    }
}

/// Validate every reachable FEM combination of a table.
pub fn validate_table(table: &BoardTable) -> ValidationReport {
    ValidationReport {
        variant: table.variant,
        combinations: ALL_FEM_KINDS
            .iter()
            .copied()
            .map(|fem| validate_table_for(table, fem))
            .collect(),
    }
}

/// A compile-time pin table plus the hardware conflicts it deliberately
/// documents. Base `claims` are always active; `fem_claims` are gated by the
/// runtime-detected FEM kind.
#[derive(Clone, Copy, Debug)]
pub struct BoardTable {
    pub board: BoardId,
    pub variant: BoardVariant,
    pub claims: &'static [Claim],
    pub fem_claims: &'static [FemClaim],
    pub known_conflicts: &'static [KnownConflict],
}

impl BoardTable {
    /// Base claims plus the conditional claims active for `fem`.
    pub fn claims_for<'a>(&'a self, fem: FemKind) -> impl Iterator<Item = &'a Claim> + 'a {
        self.claims.iter().chain(
            self.fem_claims
                .iter()
                .filter(move |conditional| conditional.gate.matches(fem))
                .map(|conditional| &conditional.claim),
        )
    }

    /// Materialised active claim list for `fem`.
    pub fn active_claims(&self, fem: FemKind) -> Vec<Claim> {
        self.claims_for(fem).copied().collect()
    }

    /// Validate every reachable FEM combination.
    pub fn validate(&self) -> ValidationReport {
        validate_table(self)
    }

    /// Validate this table for one specific FEM kind.
    pub fn validate_for(&self, fem: FemKind) -> FemValidation {
        validate_table_for(self, fem)
    }

    /// Readable multi-line table dump, including conditional rows and
    /// documented conflicts.
    pub fn to_text(&self) -> String {
        self.to_string()
    }
}

/// Readable table dump; equivalent to `table.to_string()`.
pub fn format_table(table: &BoardTable) -> String {
    table.to_string()
}

impl fmt::Display for BoardTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} [{}] — {} base + {} FEM-conditional claim(s)",
            self.board,
            self.variant,
            self.claims.len(),
            self.fem_claims.len()
        )?;
        writeln!(f, "{:<5} {:<20} {:<13} Gate", "GPIO", "Role", "Kind")?;
        writeln!(f, "{:<5} {:<20} {:<13} ----", "----", "----", "----")?;
        for claim in self.claims {
            writeln!(
                f,
                "{:<5} {:<20} {:<13} always",
                claim.gpio, claim.role, claim.kind
            )?;
        }
        for conditional in self.fem_claims {
            writeln!(
                f,
                "{:<5} {:<20} {:<13} {}",
                conditional.claim.gpio,
                conditional.claim.role,
                conditional.claim.kind,
                conditional.gate
            )?;
        }
        if !self.known_conflicts.is_empty() {
            writeln!(f, "Known hardware conflicts / source ambiguities:")?;
            for conflict in self.known_conflicts {
                writeln!(
                    f,
                    "  GPIO{}: {} / {} — {}",
                    conflict.gpio, conflict.roles[0], conflict.roles[1], conflict.reason
                )?;
            }
        }
        Ok(())
    }
}

/// A same-GPIO pair between two different variant tables. This is not an
/// error by itself: choosing the other display/touch kit changes which role
/// owns the GPIO. It makes the selection-dependent collision explicit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrossTableCollision {
    pub gpio: u8,
    pub left: Role,
    pub right: Role,
}

/// All same-GPIO role pairs between two active claim slices, sorted by GPIO.
pub fn cross_table_collisions(left: &[Claim], right: &[Claim]) -> Vec<CrossTableCollision> {
    let mut collisions = Vec::new();
    for left_claim in left {
        for right_claim in right {
            if left_claim.gpio == right_claim.gpio {
                collisions.push(CrossTableCollision {
                    gpio: left_claim.gpio,
                    left: left_claim.role,
                    right: right_claim.role,
                });
            }
        }
    }
    collisions.sort_by_key(|collision| collision.gpio);
    collisions
}

// ── Non-pin board facts ──────────────────────────────────────────────────────

/// PSRAM bus width/mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PsramMode {
    Quad,
    Octal,
}

/// PSRAM capacity and mode. `None` on [`BoardProfile::psram`] means the board
/// has no PSRAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PsramProfile {
    pub size_mb: u8,
    pub mode: PsramMode,
}

/// SX1262 TCXO supply voltage for this board.
///
/// The radio's `SetDIO3AsTcxoCtrl` command needs the actual reference-oscillator
/// supply, not a driver-wide default: the T-Deck Plus TCXO is 1.6 V, while the
/// owner measured the Heltec V4 (V4.3) TCXO at 1.8 V. A wrong value can leave
/// `BUSY` asserted during XOSC startup, so radio init fails before RX is ever
/// possible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TcxoVoltage {
    V1_6,
    V1_8,
}

/// Non-pin facts for one board/memory configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardProfile {
    pub board: BoardId,
    /// `None` for the T-Deck; `Some` for a Heltec memory part.
    pub memory: Option<MemoryVariant>,
    pub flash_mb: u8,
    pub psram: Option<PsramProfile>,
    /// Whether the board family can have an external FEM PA path. The actual
    /// part and whether that path is enabled are runtime decisions
    /// ([`FemKind`] + [`FemMode`]).
    pub fem_pa_path_capable: bool,
    /// How this board accepts text (ADR-0016 D6). This is the board family's
    /// input hardware, not a per-build preference: the T-Deck has a physical
    /// keyboard, the Heltec has no keyboard in any configuration and uses an
    /// on-screen one. [`BoardVariant::text_entry`] applies the panel
    /// qualification (the bare Heltec OLED has no UI to draw it into).
    pub text_entry: TextEntry,
    /// SX1262 reference-oscillator supply, in the board's fitted circuit.
    pub radio_tcxo: TcxoVoltage,
    /// Desired output power at the antenna connector, in dBm. This is the
    /// board's product target; the radio drive that produces it depends on the
    /// fitted FEM and the selected [`FemMode`], so it is derived through
    /// [`radio_dbm_for_antenna`] rather than programmed directly. On the
    /// Heltec the 22 dBm target is derived from the FEM's gain (a figure not
    /// cited to a datasheet in this tree) and is **not** bench-measured; see
    /// [`FemKind`].
    pub antenna_power_dbm: u8,
}

impl BoardProfile {
    /// `true` when this board family has an external FEM PA path available.
    pub const fn has_fem_pa_path(self) -> bool {
        self.fem_pa_path_capable
    }

    /// Validate a requested radio power against this board's runtime FEM
    /// state.
    pub const fn checked_radio_dbm(
        self,
        requested: u8,
        kind: FemKind,
        mode: FemMode,
    ) -> Result<u8, RadioClampError> {
        checked_radio_dbm(requested, kind, mode)
    }

    /// The SX1262 drive that produces this board's desired antenna power
    /// through `kind` in `mode`.
    pub const fn radio_dbm_for_antenna(
        self,
        kind: FemKind,
        mode: FemMode,
    ) -> Result<u8, RadioClampError> {
        radio_dbm_for_antenna(self.antenna_power_dbm, kind, mode)
    }
}

/// Why a requested radio power was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioClampError {
    /// TX is refused entirely: the FEM is disabled, or its kind is still
    /// unknown and must never enable a PA path.
    TxDisabled {
        requested: u8,
        kind: FemKind,
        mode: FemMode,
    },
    /// Requested power is above the SX1262's own 22 dBm ceiling.
    AboveRadioMax { requested: u8 },
    /// Requested power is above the safe input clamp for this FEM path/mode.
    ExceedsClamp {
        requested: u8,
        clamp_dbm: u8,
        kind: FemKind,
        mode: FemMode,
    },
}

impl fmt::Display for RadioClampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TxDisabled {
                requested,
                kind,
                mode,
            } => {
                if *kind == FemKind::Unknown {
                    write!(
                        f,
                        "requested {requested} dBm refused: FEM kind is Unknown; \
                         keeping the PA path disabled and refusing TX"
                    )
                } else {
                    write!(
                        f,
                        "requested {requested} dBm refused: FEM mode {mode:?} disables TX"
                    )
                }
            }
            Self::AboveRadioMax { requested } => write!(
                f,
                "requested {requested} dBm exceeds the radio's {RADIO_MAX_DBM} dBm ceiling"
            ),
            Self::ExceedsClamp {
                requested,
                clamp_dbm,
                kind,
                mode,
            } => write!(
                f,
                "requested {requested} dBm exceeds the {clamp_dbm} dBm {kind} {mode:?} clamp; \
                 driving 22 dBm into an enabled PA path is the documented way to destroy the front end"
            ),
        }
    }
}

impl std::error::Error for RadioClampError {}

/// Validate a requested radio power against a runtime FEM kind and mode.
///
/// Rules:
/// - `FemKind::Unknown` resolves to [`FemMode::Disabled`] for **every**
///   requested mode; TX is refused, including 0 dBm.
/// - `FemMode::Disabled` and [`FemMode::RxOnly`] refuse TX entirely.
/// - `FemMode::Bypass` allows the radio's own 22 dBm ceiling (~1 dB path
///   loss).
/// - `FemMode::Pa22` clamps to `22 - gain`: 11 dBm GC1109, 9 dBm KCT8103L.
/// - `FemMode::PaBoost28` allows the per-FEM boost radio value (21 dBm), and
///   is reachable only through [`FemMode::pa_boost_28`] with explicit 1 A+
///   supply and attached-antenna assertions.
///
/// **Driving 22 dBm into an enabled PA path is the documented way to destroy
/// the front end.** This function returns an error instead of silently
/// clamping or overdriving. `Unknown` must never enable a PA path.
pub const fn checked_radio_dbm(
    requested: u8,
    kind: FemKind,
    mode: FemMode,
) -> Result<u8, RadioClampError> {
    let resolved = mode.resolve(kind);
    if !resolved.is_tx_capable() {
        return Err(RadioClampError::TxDisabled {
            requested,
            kind,
            mode,
        });
    }

    if requested > RADIO_MAX_DBM {
        return Err(RadioClampError::AboveRadioMax { requested });
    }

    let clamp = match resolved {
        FemMode::Bypass => Some(RADIO_MAX_DBM),
        FemMode::Pa22 => kind.pa22_clamp_dbm(),
        FemMode::PaBoost28(_) => kind.pa_boost_28_radio_dbm(),
        FemMode::Disabled | FemMode::RxOnly => None,
    };
    let Some(clamp_dbm) = clamp else {
        return Err(RadioClampError::TxDisabled {
            requested,
            kind,
            mode,
        });
    };
    if requested > clamp_dbm {
        return Err(RadioClampError::ExceedsClamp {
            requested,
            clamp_dbm,
            kind,
            mode: resolved,
        });
    }
    Ok(requested)
}

/// Convert a desired antenna output power into the SX1262 drive that produces
/// it through `kind` in `mode`.
///
/// This is the inverse direction of [`checked_radio_dbm`]: a board profile
/// declares the **antenna** power it wants ([`BoardProfile::antenna_power_dbm`],
/// 22 dBm on every current board), and this function subtracts the fitted
/// FEM's gain for the PA path — 11 dBm radio for a GC1109 (11 dB gain), 9 dBm
/// for a KCT8103L (13 dB gain) — instead of asking the caller to hard-code a
/// driver-level number. Those gains are not cited to a datasheet in this tree,
/// so the resulting antenna output is a derived target, not a bench
/// measurement. `Bypass` maps to the radio's own 22 dBm ceiling; the opt-in
/// boost path keeps its per-FEM measured drive (21 dBm) because the PA
/// compresses there and the small-signal gain does not apply.
///
/// The mapped result is passed through [`checked_radio_dbm`] before it is
/// returned, so the conversion and the validator cannot disagree: a mode that
/// refuses TX (`Disabled`, `RxOnly`, or `Unknown` resolving to `Disabled`)
/// refuses here too, and a mapping that would overdrive the path is an error,
/// never a silent clamp. The `requested` field of an error names the antenna
/// power that could not be mapped.
pub const fn radio_dbm_for_antenna(
    antenna_dbm: u8,
    kind: FemKind,
    mode: FemMode,
) -> Result<u8, RadioClampError> {
    let resolved = mode.resolve(kind);
    let radio_dbm = match resolved {
        FemMode::Disabled | FemMode::RxOnly => {
            return Err(RadioClampError::TxDisabled {
                requested: antenna_dbm,
                kind,
                mode,
            })
        }
        FemMode::Bypass => antenna_dbm,
        FemMode::Pa22 => match kind.gain_db() {
            Some(gain) => antenna_dbm.saturating_sub(gain),
            None => {
                return Err(RadioClampError::TxDisabled {
                    requested: antenna_dbm,
                    kind,
                    mode,
                })
            }
        },
        FemMode::PaBoost28(_) => match kind.pa_boost_28_radio_dbm() {
            Some(radio_dbm) => radio_dbm,
            None => {
                return Err(RadioClampError::TxDisabled {
                    requested: antenna_dbm,
                    kind,
                    mode,
                })
            }
        },
    };
    checked_radio_dbm(radio_dbm, kind, resolved)
}

// ── GNSS module power control ────────────────────────────────────────────────

/// The electrical sense of a board-controlled digital line: which level
/// *asserts* it.
///
/// This type exists so polarity is a **named board fact** rather than being
/// folded into a claim row's `Kind::Output`, where it is invisible. A `Kind`
/// records that a pin is driven; it cannot say what a level *means*, and
/// driving an unknown-polarity rail is exactly how a GNSS module ends up left
/// powered with its reset asserted — or never powered at all — for a whole
/// boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActiveLevel {
    /// Asserted by driving the line LOW (e.g. a P-channel MOSFET gate).
    Low,
    /// Asserted by driving the line HIGH.
    High,
}

impl ActiveLevel {
    /// The level `PinDriver::set_level` takes (`true` = HIGH) that ASSERTS the
    /// line.
    pub const fn asserted(self) -> bool {
        matches!(self, Self::High)
    }

    /// The level that DE-ASSERTS the line.
    pub const fn deasserted(self) -> bool {
        !self.asserted()
    }

    /// Stable spelling for boot/diagnostic logs (`active-low`/`active-high`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "active-low",
            Self::High => "active-high",
        }
    }
}

/// The GNSS module control lines a board wires, with each line's **sourced**
/// active level.
///
/// Every field's level is the level that ASSERTS the line:
///
/// - `enable` asserted = module powered;
/// - `reset` asserted = module held in reset;
/// - `standby` asserted = module idle (standby); de-asserted = awake.
///
/// # Sources for the Heltec V4 levels
///
/// Two independent upstream firmware trees agree on all three, and the module's
/// own hardware-design manual agrees on two of them:
///
/// | line | level | source |
/// |------|-------|--------|
/// | enable (GPIO34) | **active LOW** | Meshtastic `variants/esp32s3/heltec_v4/variant.h`: `#define PIN_GPS_EN (34)` + `#define GPS_EN_ACTIVE LOW`; MeshCore `variants/heltec_v4/platformio.ini`: `-D PIN_GPS_EN_ACTIVE=LOW`. The gate is a P-channel MOSFET (OpenELAB's V4 schematic walk-through names Q7/AO3401A feeding the GNSS connector's VDD), so LOW = enabled — Meshtastic issue #8310 documents the inversion on this board. |
/// | reset (GPIO42) | **active LOW** | same Meshtastic header: `#define GPS_RESET_MODE LOW` (driven to that level for >100 ms, then released); MeshCore: `-D PIN_GPS_RESET_ACTIVE=LOW`; Quectel `L76K_Hardware_Design` V1.0 §4.2.1: "The module can be reset by driving RESET_N low for at least 100 ms and then releasing it." |
/// | standby (GPIO40) | **active LOW** | same Meshtastic header: `#define PIN_GPS_STANDBY (40) // An output to wake GPS, low means allow sleep, high means force wake`; Quectel `L76K_Hardware_Design` V1.0 §4.2.2 (`WAKEUP`, pin 5): "Pulling down the WAKEUP pin will make the module enter the Standby mode; after releasing the WAKEUP pin, the module will return to the Continuous mode." |
///
/// `reset`/`standby` are `Option` because the V4-R8 memory variant removes both
/// (Heltec's published V4/V4-R8 pin map: `GNSS_RST | GPIO42 | Removed`), and
/// the T-Deck wires neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GnssPowerLines {
    /// Module supply gate (`Role::GnssEn`).
    pub enable: ActiveLevel,
    /// Module reset (`Role::GnssRst`).
    pub reset: Option<ActiveLevel>,
    /// Module standby/wake (`Role::GnssStandby`).
    pub standby: Option<ActiveLevel>,
}

/// Heltec V4 **R2** GNSS control-line facts — the levels are sourced in
/// [`GnssPowerLines`]'s doc.
pub const HELTEC_V4_R2_GNSS_POWER: GnssPowerLines = GnssPowerLines {
    enable: ActiveLevel::Low,
    reset: Some(ActiveLevel::Low),
    standby: Some(ActiveLevel::Low),
};

/// Heltec V4 **R8** GNSS control-line facts: the enable moved to GPIO42 and
/// both reset and standby were removed (Heltec's published V4-R8 pin map;
/// Meshtastic `variants/esp32s3/heltec_v4_r8/variant.h` defines only
/// `PIN_GPS_EN (42)` + `GPS_EN_ACTIVE LOW`).
pub const HELTEC_V4_R8_GNSS_POWER: GnssPowerLines = GnssPowerLines {
    enable: ActiveLevel::Low,
    reset: None,
    standby: None,
};

/// What this board lets the firmware do to its GNSS module's power lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GnssPower {
    /// No enable/reset/standby line runs from the ESP32 to the module — the
    /// T-Deck Plus. Meshtastic's T-Deck variant defines neither `PIN_GPS_EN`
    /// nor `PIN_GPS_STANDBY`, and ADR-0014 D5 row 9 records the same hardware
    /// fact from this project's own power campaign. The firmware must not
    /// touch any GPIO for GNSS power: the module sits on an always-on rail and
    /// runs from board power-up.
    AlwaysPowered,
    /// Control lines are wired AND their active levels are sourced (see
    /// [`GnssPowerLines`]): the boot sequence may drive them.
    Controlled(GnssPowerLines),
    /// The claim table assigns GNSS control roles to this variant, but no
    /// sourced active levels exist for it. **Fail closed**: drive nothing.
    /// This is where a newly added board lands if someone writes
    /// `Kind::Output` rows without recording polarity — see
    /// [`gnss_power_decision`].
    Unsourced,
}

impl GnssPower {
    /// The sourced line facts, when this board may be driven at all.
    pub const fn lines(self) -> Option<GnssPowerLines> {
        match self {
            Self::Controlled(lines) => Some(lines),
            Self::AlwaysPowered | Self::Unsourced => None,
        }
    }

    /// Stable spelling for the boot log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysPowered => "always-powered",
            Self::Controlled(_) => "controlled",
            Self::Unsourced => "unsourced (fail-closed)",
        }
    }
}

/// Decide what may be driven, from (a) whether the claim table assigns any
/// GNSS control role to the variant and (b) whether sourced active levels
/// exist for it.
///
/// Split out of [`gnss_power`] so the fail-closed branch is host-testable
/// without needing a board that actually has unsourced lines. It is
/// deliberately total: a claim without sourced levels can never reach
/// [`GnssPower::Controlled`].
pub const fn gnss_power_decision(
    claims_control: bool,
    sourced: Option<GnssPowerLines>,
) -> GnssPower {
    match (claims_control, sourced) {
        (true, Some(lines)) => GnssPower::Controlled(lines),
        (true, None) => GnssPower::Unsourced,
        (false, _) => GnssPower::AlwaysPowered,
    }
}

/// This variant's GNSS power model — see [`GnssPower`].
pub fn gnss_power(variant: BoardVariant) -> GnssPower {
    let claims_control = [Role::GnssEn, Role::GnssRst, Role::GnssStandby]
        .iter()
        .any(|&role| claims_role(variant, role));
    gnss_power_decision(claims_control, sourced_gnss_lines(variant))
}

/// Whether any reachable FEM state claims `role` on `variant`.
pub fn claims_role(variant: BoardVariant, role: Role) -> bool {
    ALL_FEM_KINDS
        .iter()
        .any(|&fem| variant.gpio_for(role, fem).is_some())
}

/// Sourced control-line levels for `variant`, or `None` when they are not
/// established from a source.
///
/// **This is the table to extend when a board gains GNSS control lines** — not
/// the claim table alone. A claim row without an entry here makes
/// [`gnss_power`] answer [`GnssPower::Unsourced`], which the firmware treats as
/// "drive nothing".
const fn sourced_gnss_lines(variant: BoardVariant) -> Option<GnssPowerLines> {
    match variant {
        BoardVariant::TDeckPlus => None,
        BoardVariant::HeltecV4 {
            memory: MemoryVariant::R2,
            ..
        } => Some(HELTEC_V4_R2_GNSS_POWER),
        BoardVariant::HeltecV4 {
            memory: MemoryVariant::R8,
            ..
        } => Some(HELTEC_V4_R8_GNSS_POWER),
    }
}

// ── Board profiles ───────────────────────────────────────────────────────────

pub const T_DECK_PLUS_PROFILE: BoardProfile = BoardProfile {
    board: BoardId::TDeckPlus,
    memory: None,
    flash_mb: 16,
    psram: Some(PsramProfile {
        size_mb: 8,
        mode: PsramMode::Octal,
    }),
    fem_pa_path_capable: false,
    text_entry: TextEntry::PhysicalKeyboard,
    radio_tcxo: TcxoVoltage::V1_6,
    antenna_power_dbm: 22,
};

pub const HELTEC_V4_R2_PROFILE: BoardProfile = BoardProfile {
    board: BoardId::HeltecV4,
    memory: Some(MemoryVariant::R2),
    flash_mb: 16,
    psram: Some(PsramProfile {
        size_mb: 2,
        mode: PsramMode::Quad,
    }),
    fem_pa_path_capable: true,
    text_entry: TextEntry::OnScreen,
    radio_tcxo: TcxoVoltage::V1_8,
    antenna_power_dbm: 22,
};

pub const HELTEC_V4_R8_PROFILE: BoardProfile = BoardProfile {
    board: BoardId::HeltecV4,
    memory: Some(MemoryVariant::R8),
    flash_mb: 16,
    psram: Some(PsramProfile {
        size_mb: 8,
        mode: PsramMode::Octal,
    }),
    fem_pa_path_capable: true,
    text_entry: TextEntry::OnScreen,
    radio_tcxo: TcxoVoltage::V1_8,
    antenna_power_dbm: 22,
};

// ── T-Deck Plus ──────────────────────────────────────────────────────────────

/// T-Deck Plus claims.
///
/// The LCD shares the radio's SPI SCK/MOSI (GPIO40/41), so there are no
/// separate `LcdSck`/`LcdMosi` rows to duplicate those lines. The touch
/// controller and keyboard both sit on the GPIO18/8 I2C bus.
///
/// GPIO0 and GPIO3 are also ESP32-S3 boot straps (the repository's
/// `firmware/src/radio.rs` notes this explicitly), so the trackball click/up
/// inputs are marked `StrapInput` even though the supplied T-Deck row only
/// annotated the radio DIO1 strap.
pub const T_DECK_PLUS_CLAIMS: &[Claim] = &[
    Claim {
        gpio: 10,
        role: Role::BoardPowerOn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 40,
        role: Role::RadioSck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 41,
        role: Role::RadioMosi,
        kind: Kind::Output,
    },
    Claim {
        gpio: 38,
        role: Role::RadioMiso,
        kind: Kind::Input,
    },
    Claim {
        gpio: 9,
        role: Role::RadioCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 17,
        role: Role::RadioRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 13,
        role: Role::RadioBusy,
        kind: Kind::Input,
    },
    Claim {
        gpio: 45,
        role: Role::RadioDio1,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 12,
        role: Role::LcdCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 11,
        role: Role::LcdDc,
        kind: Kind::Output,
    },
    // GPIO16 is documented both as LCD reset and as GT911 touch interrupt.
    // Keep both roles so the duplicate is visible; the pair is declared in
    // T_DECK_PLUS_KNOWN_CONFLICTS below.
    Claim {
        gpio: 16,
        role: Role::LcdRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 42,
        role: Role::LcdBacklight,
        kind: Kind::Output,
    },
    Claim {
        gpio: 18,
        role: Role::TouchSda,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 8,
        role: Role::TouchScl,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 16,
        role: Role::TouchInt,
        kind: Kind::Input,
    },
    Claim {
        gpio: 3,
        role: Role::TrackballUp,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 15,
        role: Role::TrackballDown,
        kind: Kind::Input,
    },
    Claim {
        gpio: 1,
        role: Role::TrackballLeft,
        kind: Kind::Input,
    },
    Claim {
        gpio: 2,
        role: Role::TrackballRight,
        kind: Kind::Input,
    },
    Claim {
        gpio: 0,
        role: Role::TrackballClick,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 7,
        role: Role::I2sBck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 5,
        role: Role::I2sWs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 6,
        role: Role::I2sDout,
        kind: Kind::Output,
    },
    Claim {
        gpio: 4,
        role: Role::BatteryAdc,
        kind: Kind::Analog,
    },
    Claim {
        gpio: 43,
        role: Role::GnssTx,
        kind: Kind::Output,
    },
    Claim {
        gpio: 44,
        role: Role::GnssRx,
        kind: Kind::Input,
    },
    // Spare/board-owned. The firmware's diagnostics-only bus-hold probe also
    // uses this pin today; the board table still marks it unavailable to
    // generic code.
    Claim {
        gpio: 39,
        role: Role::BoardReserved(39),
        kind: Kind::Reserved,
    },
];

pub const T_DECK_PLUS_KNOWN_CONFLICTS: &[KnownConflict] = &[KnownConflict {
    gpio: 16,
    roles: [Role::LcdRst, Role::TouchInt],
    reason: "GPIO16 is driven as LCD reset but is also documented as the GT911 touch interrupt; \
             LCD reset owns the pin, so touch INT is not usable on this board",
}];

pub const T_DECK_PLUS_TABLE: BoardTable = BoardTable {
    board: BoardId::TDeckPlus,
    variant: BoardVariant::TDeckPlus,
    claims: T_DECK_PLUS_CLAIMS,
    fem_claims: &[],
    known_conflicts: T_DECK_PLUS_KNOWN_CONFLICTS,
};

// ── Heltec V4 R2 (2 MB quad PSRAM) ───────────────────────────────────────────

/// Heltec V4 R2 Bare claims. The Bare and TftKit tables spell the common rows
/// out separately because stable Rust cannot concatenate const slices in an
/// array literal. The FEM revision is not fixed by R2: GPIO5/GPIO46 are gated
/// by runtime [`FemKind`] in [`HELTEC_V4_R2_FEM_CLAIMS`].
const HELTEC_V4_R2_BARE_CLAIMS: &[Claim] = &[
    // common claims
    Claim {
        gpio: 9,
        role: Role::RadioSck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 10,
        role: Role::RadioMosi,
        kind: Kind::Output,
    },
    Claim {
        gpio: 11,
        role: Role::RadioMiso,
        kind: Kind::Input,
    },
    Claim {
        gpio: 8,
        role: Role::RadioCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 12,
        role: Role::RadioRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 13,
        role: Role::RadioBusy,
        kind: Kind::Input,
    },
    Claim {
        gpio: 14,
        role: Role::RadioDio1,
        kind: Kind::Input,
    },
    Claim {
        gpio: 7,
        role: Role::FemLdo,
        kind: Kind::Output,
    },
    Claim {
        gpio: 2,
        role: Role::FemCsd,
        kind: Kind::Output,
    },
    // Vext is ACTIVE LOW: drive LOW to enable the external rail.
    Claim {
        gpio: 36,
        role: Role::VextEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 37,
        role: Role::AdcCtrl,
        kind: Kind::Output,
    },
    Claim {
        gpio: 0,
        role: Role::ButtonUser,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 35,
        role: Role::StatusLed,
        kind: Kind::Output,
    },
    Claim {
        gpio: 6,
        role: Role::Buzzer,
        kind: Kind::Output,
    },
    Claim {
        gpio: 1,
        role: Role::BatteryAdc,
        kind: Kind::Analog,
    },
    Claim {
        gpio: 34,
        role: Role::GnssEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 42,
        role: Role::GnssRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 38,
        role: Role::GnssTx,
        kind: Kind::Output,
    },
    Claim {
        gpio: 39,
        role: Role::GnssRx,
        kind: Kind::Input,
    },
    Claim {
        gpio: 40,
        role: Role::GnssStandby,
        kind: Kind::Output,
    },
    Claim {
        gpio: 41,
        role: Role::GnssPps,
        kind: Kind::Input,
    },
    Claim {
        gpio: 4,
        role: Role::I2cSda,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 3,
        role: Role::I2cScl,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 19,
        role: Role::UsbDm,
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 20,
        role: Role::UsbDp,
        kind: Kind::Reserved,
    },
    // bare display
    Claim {
        gpio: 17,
        role: Role::OledSda,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 18,
        role: Role::OledScl,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 21,
        role: Role::OledRst,
        kind: Kind::Output,
    },
];

/// Heltec V4 R2 TftKit claims. The GPIO17/18/21 LCD rows here collide with
/// the Bare variant's OLED rows; the two tables are never combined, and the
/// cross-variant test makes that panel selection explicit. FEM control lines
/// are the same runtime-gated rows as the Bare table.
const HELTEC_V4_R2_TFT_KIT_CLAIMS: &[Claim] = &[
    // common claims
    Claim {
        gpio: 9,
        role: Role::RadioSck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 10,
        role: Role::RadioMosi,
        kind: Kind::Output,
    },
    Claim {
        gpio: 11,
        role: Role::RadioMiso,
        kind: Kind::Input,
    },
    Claim {
        gpio: 8,
        role: Role::RadioCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 12,
        role: Role::RadioRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 13,
        role: Role::RadioBusy,
        kind: Kind::Input,
    },
    Claim {
        gpio: 14,
        role: Role::RadioDio1,
        kind: Kind::Input,
    },
    Claim {
        gpio: 7,
        role: Role::FemLdo,
        kind: Kind::Output,
    },
    Claim {
        gpio: 2,
        role: Role::FemCsd,
        kind: Kind::Output,
    },
    // Vext is ACTIVE LOW: drive LOW to enable the external rail.
    Claim {
        gpio: 36,
        role: Role::VextEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 37,
        role: Role::AdcCtrl,
        kind: Kind::Output,
    },
    Claim {
        gpio: 0,
        role: Role::ButtonUser,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 35,
        role: Role::ButtonAux,
        kind: Kind::Input,
    },
    Claim {
        gpio: 6,
        role: Role::Buzzer,
        kind: Kind::Output,
    },
    Claim {
        gpio: 1,
        role: Role::BatteryAdc,
        kind: Kind::Analog,
    },
    Claim {
        gpio: 34,
        role: Role::GnssEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 42,
        role: Role::GnssRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 38,
        role: Role::GnssTx,
        kind: Kind::Output,
    },
    Claim {
        gpio: 39,
        role: Role::GnssRx,
        kind: Kind::Input,
    },
    Claim {
        gpio: 40,
        role: Role::GnssStandby,
        kind: Kind::Output,
    },
    Claim {
        gpio: 41,
        role: Role::GnssPps,
        kind: Kind::Input,
    },
    Claim {
        gpio: 4,
        role: Role::I2cSda,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 3,
        role: Role::I2cScl,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 19,
        role: Role::UsbDm,
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 20,
        role: Role::UsbDp,
        kind: Kind::Reserved,
    },
    // TFT kit display + touch
    Claim {
        gpio: 17,
        role: Role::LcdSck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 33,
        role: Role::LcdMosi,
        kind: Kind::Output,
    },
    Claim {
        gpio: 15,
        role: Role::LcdCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 16,
        role: Role::LcdDc,
        kind: Kind::Output,
    },
    Claim {
        gpio: 18,
        role: Role::LcdRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 21,
        role: Role::LcdBacklight,
        kind: Kind::Output,
    },
    Claim {
        gpio: 47,
        role: Role::TouchSda,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 48,
        role: Role::TouchScl,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 45,
        role: Role::TouchInt,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 44,
        role: Role::TouchRst,
        kind: Kind::Output,
    },
];

/// Heltec V4 FEM control lines. These are conditional, not duplicated tables:
/// GC1109 uses GPIO46 as CPS and leaves GPIO5 reserved; KCT8103L uses GPIO5
/// as CTX and takes CPS from DIO2, so GPIO46 is not a FEM line. `Unknown`
/// reserves both pins so a first-boot board cannot drive an uncertain FEM
/// line.
///
/// See also [`HELTEC_V4_FEM_IDENTIFY_AUX_GPIO`] — GPIO46 is the companion line
/// the FEM revision-identify sequence holds LOW on every revision.
const HELTEC_V4_R2_FEM_CLAIMS: &[FemClaim] = &[
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::FemCps,
            kind: Kind::StrapInput,
        },
        gate: FemGate::Only(FemKind::Gc1109),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::BoardReserved(5),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Gc1109),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::FemCtx,
            kind: Kind::Output,
        },
        gate: FemGate::Only(FemKind::Kct8103L),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::BoardReserved(5),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Unknown),
    },
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::BoardReserved(46),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Unknown),
    },
];

/// GPIO46 — the FEM revision-identify companion line.
///
/// The identify sequence drives this line LOW together with CSD (GPIO2)
/// *before* the FEM LDO is enabled, then reads GPIO2 to tell GC1109 from
/// KCT8103L. On a GC1109 revision this is exactly [`Role::FemCps`]; on a
/// KCT8103L revision the tables mark it `BoardReserved(46)` (R2) or
/// `StatusLed` (R8 Bare), because it is not a FEM line there — but holding it
/// LOW is harmless on every revision, which is why the sequence (and any
/// future production auto-detect) does it unconditionally.
///
/// Exported as a named constant rather than a literal in the probe so the
/// number stays in lockstep with the tables; the test below pins that it is
/// the same pin as the GC1109 `FemCps` row on every Heltec variant.
pub const HELTEC_V4_FEM_IDENTIFY_AUX_GPIO: u8 = 46;

pub const HELTEC_V4_R2_BARE_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4,
    variant: BoardVariant::HeltecV4 {
        memory: MemoryVariant::R2,
        panel: PanelVariant::Bare,
    },
    claims: HELTEC_V4_R2_BARE_CLAIMS,
    fem_claims: HELTEC_V4_R2_FEM_CLAIMS,
    known_conflicts: &[],
};

pub const HELTEC_V4_R2_TFT_KIT_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4,
    variant: BoardVariant::HeltecV4 {
        memory: MemoryVariant::R2,
        panel: PanelVariant::TftKit,
    },
    claims: HELTEC_V4_R2_TFT_KIT_CLAIMS,
    fem_claims: HELTEC_V4_R2_FEM_CLAIMS,
    known_conflicts: &[],
};

// ── Heltec V4 R8 (ESP32-S3R8, 8 MB octal PSRAM) ─────────────────────────────

/// Heltec V4 R8 Bare claims. Memory R8 only: the octal PSRAM bus occupies
/// GPIO33-37, so those five pins are always `Reserved` on this memory part.
///
/// Verified against Meshtastic `master` (6d41e279..., `variants/esp32s3/
/// heltec_v4_r8/{variant.h,platformio.ini}`), MeshCore `main` (75b04ef...,
/// `variants/heltec_v4_r8/{platformio.ini,HeltecV4R8Board.cpp}`), and the
/// Heltec WiFi LoRa 32 V4-R8 pin table. The R8 board genuinely moves Vext to
/// GPIO40 and GNSS enable to GPIO42, removes GNSS reset/standby and the ADC
/// divider enable, and uses GPIO46 as LED/button rather than a second GNSS
/// control. GPIO35 is inside the octal-PSRAM range and is not usable.
/// R8 Bare panel: SSD1306 OLED on GPIO17/18, reset GPIO21. GPIO46 carries the
/// R8 status LED for the KCT8103L revision (Meshtastic `LED_POWER=46`,
/// MeshCore `P_LORA_TX_LED=46`); it is FEM CPS instead on a GC1109 revision.
const HELTEC_V4_R8_BARE_CLAIMS: &[Claim] = &[
    // R8 common rows
    Claim {
        gpio: 9,
        role: Role::RadioSck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 10,
        role: Role::RadioMosi,
        kind: Kind::Output,
    },
    Claim {
        gpio: 11,
        role: Role::RadioMiso,
        kind: Kind::Input,
    },
    Claim {
        gpio: 8,
        role: Role::RadioCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 12,
        role: Role::RadioRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 13,
        role: Role::RadioBusy,
        kind: Kind::Input,
    },
    Claim {
        gpio: 14,
        role: Role::RadioDio1,
        kind: Kind::Input,
    },
    Claim {
        gpio: 7,
        role: Role::FemLdo,
        kind: Kind::Output,
    },
    Claim {
        gpio: 2,
        role: Role::FemCsd,
        kind: Kind::Output,
    },
    Claim {
        gpio: 33,
        role: Role::BoardReserved(33),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 34,
        role: Role::BoardReserved(34),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 35,
        role: Role::BoardReserved(35),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 36,
        role: Role::BoardReserved(36),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 37,
        role: Role::BoardReserved(37),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 40,
        role: Role::VextEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 0,
        role: Role::ButtonUser,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 1,
        role: Role::BatteryAdc,
        kind: Kind::Analog,
    },
    Claim {
        gpio: 42,
        role: Role::GnssEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 38,
        role: Role::GnssTx,
        kind: Kind::Output,
    },
    Claim {
        gpio: 39,
        role: Role::GnssRx,
        kind: Kind::Input,
    },
    Claim {
        gpio: 41,
        role: Role::GnssPps,
        kind: Kind::Input,
    },
    Claim {
        gpio: 19,
        role: Role::UsbDm,
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 20,
        role: Role::UsbDp,
        kind: Kind::Reserved,
    },
    // bare OLED panel
    Claim {
        gpio: 17,
        role: Role::OledSda,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 18,
        role: Role::OledScl,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 21,
        role: Role::OledRst,
        kind: Kind::Output,
    },
];

/// R8 TFT panel. The R8 TFT kit is not the R2 TFT pinout: Meshtastic and
/// MeshCore both move the LCD to SCK16/MOSI15/MISO45/CS47/DC48/BL44 and the
/// touch I2C to 17/18, with buzzer on GPIO4. GPIO46 is button2 on the
/// KCT8103L revision; it is FEM CPS on GC1109.
///
/// GPIO21 is a documented source ambiguity: Meshtastic R8 TFT uses it as the
/// LCD reset (`LGFX_PIN_RST=21`), while MeshCore R8 TFT sets
/// `PIN_TFT_RST=-1` and uses GPIO21 as `PIN_TOUCH_RST`. Both are reset
/// outputs; the table keeps `LcdRst` and does not double-claim the pin.
const HELTEC_V4_R8_TFT_KIT_CLAIMS: &[Claim] = &[
    // R8 common rows
    Claim {
        gpio: 9,
        role: Role::RadioSck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 10,
        role: Role::RadioMosi,
        kind: Kind::Output,
    },
    Claim {
        gpio: 11,
        role: Role::RadioMiso,
        kind: Kind::Input,
    },
    Claim {
        gpio: 8,
        role: Role::RadioCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 12,
        role: Role::RadioRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 13,
        role: Role::RadioBusy,
        kind: Kind::Input,
    },
    Claim {
        gpio: 14,
        role: Role::RadioDio1,
        kind: Kind::Input,
    },
    Claim {
        gpio: 7,
        role: Role::FemLdo,
        kind: Kind::Output,
    },
    Claim {
        gpio: 2,
        role: Role::FemCsd,
        kind: Kind::Output,
    },
    Claim {
        gpio: 33,
        role: Role::BoardReserved(33),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 34,
        role: Role::BoardReserved(34),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 35,
        role: Role::BoardReserved(35),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 36,
        role: Role::BoardReserved(36),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 37,
        role: Role::BoardReserved(37),
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 40,
        role: Role::VextEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 0,
        role: Role::ButtonUser,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 1,
        role: Role::BatteryAdc,
        kind: Kind::Analog,
    },
    Claim {
        gpio: 42,
        role: Role::GnssEn,
        kind: Kind::Output,
    },
    Claim {
        gpio: 38,
        role: Role::GnssTx,
        kind: Kind::Output,
    },
    Claim {
        gpio: 39,
        role: Role::GnssRx,
        kind: Kind::Input,
    },
    Claim {
        gpio: 41,
        role: Role::GnssPps,
        kind: Kind::Input,
    },
    Claim {
        gpio: 19,
        role: Role::UsbDm,
        kind: Kind::Reserved,
    },
    Claim {
        gpio: 20,
        role: Role::UsbDp,
        kind: Kind::Reserved,
    },
    // TFT panel (verified against both upstream R8 TFT kits)
    Claim {
        gpio: 16,
        role: Role::LcdSck,
        kind: Kind::Output,
    },
    Claim {
        gpio: 15,
        role: Role::LcdMosi,
        kind: Kind::Output,
    },
    Claim {
        gpio: 45,
        role: Role::LcdMiso,
        kind: Kind::Input,
    },
    Claim {
        gpio: 47,
        role: Role::LcdCs,
        kind: Kind::Output,
    },
    Claim {
        gpio: 48,
        role: Role::LcdDc,
        kind: Kind::Output,
    },
    Claim {
        gpio: 21,
        role: Role::LcdRst,
        kind: Kind::Output,
    },
    Claim {
        gpio: 44,
        role: Role::LcdBacklight,
        kind: Kind::Output,
    },
    Claim {
        gpio: 17,
        role: Role::TouchSda,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 18,
        role: Role::TouchScl,
        kind: Kind::Bidirectional,
    },
    Claim {
        gpio: 4,
        role: Role::Buzzer,
        kind: Kind::Output,
    },
];

/// R8 Bare conditional FEM rows. On KCT8103L GPIO46 is the status LED; on
/// GC1109 it is FEM CPS. `Unknown` reserves both GPIO5 and GPIO46.
const HELTEC_V4_R8_BARE_FEM_CLAIMS: &[FemClaim] = &[
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::FemCps,
            kind: Kind::StrapInput,
        },
        gate: FemGate::Only(FemKind::Gc1109),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::BoardReserved(5),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Gc1109),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::FemCtx,
            kind: Kind::Output,
        },
        gate: FemGate::Only(FemKind::Kct8103L),
    },
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::StatusLed,
            kind: Kind::Output,
        },
        gate: FemGate::Only(FemKind::Kct8103L),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::BoardReserved(5),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Unknown),
    },
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::BoardReserved(46),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Unknown),
    },
];

/// R8 TFT conditional FEM rows. On KCT8103L GPIO46 is button2; on GC1109 it
/// is FEM CPS. `Unknown` reserves both GPIO5 and GPIO46.
const HELTEC_V4_R8_TFT_FEM_CLAIMS: &[FemClaim] = &[
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::FemCps,
            kind: Kind::StrapInput,
        },
        gate: FemGate::Only(FemKind::Gc1109),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::BoardReserved(5),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Gc1109),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::FemCtx,
            kind: Kind::Output,
        },
        gate: FemGate::Only(FemKind::Kct8103L),
    },
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::ButtonAux,
            kind: Kind::StrapInput,
        },
        gate: FemGate::Only(FemKind::Kct8103L),
    },
    FemClaim {
        claim: Claim {
            gpio: 5,
            role: Role::BoardReserved(5),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Unknown),
    },
    FemClaim {
        claim: Claim {
            gpio: 46,
            role: Role::BoardReserved(46),
            kind: Kind::Reserved,
        },
        gate: FemGate::Only(FemKind::Unknown),
    },
];

/// Source ambiguities on the R8 TFT kit. Neither is a duplicate claim (the
/// table picks one role), but the conflicting upstream roles are recorded here
/// and printed by the table dump.
const HELTEC_V4_R8_TFT_KNOWN_CONFLICTS: &[KnownConflict] = &[
    KnownConflict {
        gpio: 21,
        roles: [Role::LcdRst, Role::TouchRst],
        reason: "Meshtastic R8 TFT uses GPIO21 as LGFX_PIN_RST; MeshCore R8 TFT uses GPIO21 as \
                 PIN_TOUCH_RST with PIN_TFT_RST=-1. Both are reset outputs; the table keeps \
                 LcdRst and does not double-claim the pin",
    },
    KnownConflict {
        gpio: 46,
        roles: [Role::ButtonAux, Role::StatusLed],
        reason: "Meshtastic R8 TFT defines GPIO46 as PIN_BUTTON2; MeshCore R8 TFT defines it as \
                 P_LORA_TX_LED. The table keeps the input role (button2) because an input is \
                 the conservative choice when the LED/button function is ambiguous",
    },
];

pub const HELTEC_V4_R8_BARE_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4,
    variant: BoardVariant::HeltecV4 {
        memory: MemoryVariant::R8,
        panel: PanelVariant::Bare,
    },
    claims: HELTEC_V4_R8_BARE_CLAIMS,
    fem_claims: HELTEC_V4_R8_BARE_FEM_CLAIMS,
    known_conflicts: &[],
};

pub const HELTEC_V4_R8_TFT_KIT_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4,
    variant: BoardVariant::HeltecV4 {
        memory: MemoryVariant::R8,
        panel: PanelVariant::TftKit,
    },
    claims: HELTEC_V4_R8_TFT_KIT_CLAIMS,
    fem_claims: HELTEC_V4_R8_TFT_FEM_CLAIMS,
    known_conflicts: HELTEC_V4_R8_TFT_KNOWN_CONFLICTS,
};

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn heltec(memory: MemoryVariant, panel: PanelVariant) -> BoardVariant {
        BoardVariant::HeltecV4 { memory, panel }
    }

    fn assert_single_claim(claims: &[Claim], gpio: u8, role: Role, kind: Kind) -> &Claim {
        let matches: Vec<&Claim> = claims_on_gpio(claims, gpio).collect();
        assert_eq!(
            matches.len(),
            1,
            "expected exactly one claim on GPIO{gpio}, got {matches:?}"
        );
        let claim = matches[0];
        assert_eq!(claim.role, role, "wrong role on GPIO{gpio}");
        assert_eq!(claim.kind, kind, "wrong kind on GPIO{gpio}");
        claim
    }

    #[test]
    fn every_table_validates_in_every_fem_combination() {
        for &variant in ALL_BOARD_VARIANTS {
            let report = variant.validate();
            assert_eq!(
                report.combinations.len(),
                ALL_FEM_KINDS.len(),
                "{variant}: expected one validation per FEM state"
            );
            assert_eq!(
                report.combinations.len(),
                3,
                "{variant}: sweep must include GC1109, KCT8103L and Unknown"
            );
            for combination in &report.combinations {
                assert!(
                    combination.violations.is_empty(),
                    "{} / {} has violations:\n{}\n\n{}",
                    variant,
                    combination.fem,
                    combination
                        .violations
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("\n"),
                    variant.table()
                );
            }
            assert!(report.is_ok(), "{variant} did not pass its FEM sweep");
            assert_eq!(report.violations().count(), 0);
        }
    }

    #[test]
    fn table_row_counts_are_pinned() {
        let tdeck = BoardVariant::TDeckPlus;
        assert_eq!(tdeck.claims().len(), 27);
        assert_eq!(tdeck.table().fem_claims.len(), 0);

        let r2_bare = heltec(MemoryVariant::R2, PanelVariant::Bare);
        assert_eq!(r2_bare.claims().len(), 28);
        assert_eq!(r2_bare.table().fem_claims.len(), 5);
        assert_eq!(r2_bare.active_claims(FemKind::Gc1109).len(), 30);
        assert_eq!(r2_bare.active_claims(FemKind::Kct8103L).len(), 29);
        assert_eq!(r2_bare.active_claims(FemKind::Unknown).len(), 30);

        let r2_tft = heltec(MemoryVariant::R2, PanelVariant::TftKit);
        assert_eq!(r2_tft.claims().len(), 35);
        assert_eq!(r2_tft.table().fem_claims.len(), 5);
        assert_eq!(r2_tft.active_claims(FemKind::Gc1109).len(), 37);
        assert_eq!(r2_tft.active_claims(FemKind::Kct8103L).len(), 36);
        assert_eq!(r2_tft.active_claims(FemKind::Unknown).len(), 37);

        let r8_bare = heltec(MemoryVariant::R8, PanelVariant::Bare);
        assert_eq!(r8_bare.claims().len(), 26);
        assert_eq!(r8_bare.table().fem_claims.len(), 6);
        for fem in ALL_FEM_KINDS {
            assert_eq!(r8_bare.active_claims(*fem).len(), 28);
        }

        let r8_tft = heltec(MemoryVariant::R8, PanelVariant::TftKit);
        assert_eq!(r8_tft.claims().len(), 33);
        assert_eq!(r8_tft.table().fem_claims.len(), 6);
        for fem in ALL_FEM_KINDS {
            assert_eq!(r8_tft.active_claims(*fem).len(), 35);
        }
    }

    /// The buzzer line per variant, and the kit-only "may drive it" gate.
    ///
    /// Pinned because it is the policy the Heltec build's LEDC sink hangs off
    /// (`board_pins::BUZZER_FITTED`): a wrong `true` on a bare board would
    /// drive a pin whose load this firmware cannot know.
    #[test]
    fn buzzer_role_and_kit_only_gate_are_pinned() {
        use FemKind::Kct8103L;

        let r2_bare = heltec(MemoryVariant::R2, PanelVariant::Bare);
        let r2_tft = heltec(MemoryVariant::R2, PanelVariant::TftKit);
        let r8_bare = heltec(MemoryVariant::R8, PanelVariant::Bare);
        let r8_tft = heltec(MemoryVariant::R8, PanelVariant::TftKit);

        // The R2 expansion board's buzzer line is GPIO6 (Meshtastic's
        // `heltec_v4` target: `PIN_BUZZER=6`; Heltec's kit guide: "Set the
        // buzzer pin to pin6"). The R8 kit re-routed it to GPIO4.
        assert_eq!(r2_tft.gpio_for(Role::Buzzer, Kct8103L), Some(6));
        assert_eq!(r8_tft.gpio_for(Role::Buzzer, Kct8103L), Some(4));
        // R2 Bare keeps the same expansion-board line (non-touch kits expose it
        // too); R8 Bare has no such line at all.
        assert_eq!(r2_bare.gpio_for(Role::Buzzer, Kct8103L), Some(6));
        assert_eq!(r8_bare.gpio_for(Role::Buzzer, Kct8103L), None);
        // The T-Deck has no `Role::Buzzer`: its audio is I2S.
        assert_eq!(
            BoardVariant::TDeckPlus.gpio_for(Role::Buzzer, Kct8103L),
            None
        );

        // …but the firmware may only DRIVE it on a fitted kit.
        assert!(r2_tft.buzzer_fitted());
        assert!(r8_tft.buzzer_fitted());
        assert!(!r2_bare.buzzer_fitted());
        assert!(!r8_bare.buzzer_fitted());
        assert!(!BoardVariant::TDeckPlus.buzzer_fitted());
    }

    #[test]
    fn every_role_in_every_active_table_is_retrievable_by_lookup() {
        for &variant in ALL_BOARD_VARIANTS {
            for &fem in ALL_FEM_KINDS {
                let active = variant.active_claims(fem);
                for claim in &active {
                    assert_eq!(
                        role_gpio(&active, claim.role),
                        Some(claim.gpio),
                        "{variant} / {fem}: role {} should resolve to GPIO{}",
                        claim.role,
                        claim.gpio
                    );
                    assert_eq!(
                        variant.gpio_for(claim.role, fem),
                        Some(claim.gpio),
                        "{variant} / {fem}: BoardVariant::gpio_for({}) mismatch",
                        claim.role
                    );
                }
            }
        }
    }

    #[test]
    fn t_deck_gpio16_conflict_is_visible_and_documented_in_every_fem_state() {
        let variant = BoardVariant::TDeckPlus;
        for &fem in ALL_FEM_KINDS {
            assert_eq!(variant.gpio_for(Role::LcdRst, fem), Some(16));
            assert_eq!(variant.gpio_for(Role::TouchInt, fem), Some(16));

            let raw = validate_claims(variant.claims());
            let duplicate = raw
                .iter()
                .find(|violation| {
                    matches!(
                        violation,
                        Violation::DuplicateGpio {
                            gpio: 16,
                            first: Role::LcdRst,
                            second: Role::TouchInt,
                        }
                    )
                })
                .unwrap_or_else(|| panic!("raw validator missed GPIO16 conflict: {raw:?}"));
            assert!(duplicate.to_string().contains("LcdRst"));
            assert!(duplicate.to_string().contains("TouchInt"));

            let report = variant.validate();
            let combination = report.for_fem(fem).expect("FEM sweep missing state");
            assert!(combination.violations.is_empty());
            assert_eq!(combination.documented_conflicts.len(), 1);
            assert!(T_DECK_PLUS_KNOWN_CONFLICTS[0].matches(&combination.documented_conflicts[0]));
            assert_eq!(
                find_duplicate_gpio_for(variant.table(), fem),
                Some((16, Role::LcdRst, Role::TouchInt))
            );
        }
    }

    #[test]
    fn heltec_bare_and_kit_collide_on_17_18_21_only_across_variants() {
        for (bare, kit, expected) in [
            (
                heltec(MemoryVariant::R2, PanelVariant::Bare),
                heltec(MemoryVariant::R2, PanelVariant::TftKit),
                vec![
                    (17, Role::OledSda, Role::LcdSck),
                    (18, Role::OledScl, Role::LcdRst),
                    (21, Role::OledRst, Role::LcdBacklight),
                    (35, Role::StatusLed, Role::ButtonAux),
                ],
            ),
            (
                heltec(MemoryVariant::R8, PanelVariant::Bare),
                heltec(MemoryVariant::R8, PanelVariant::TftKit),
                vec![
                    (17, Role::OledSda, Role::TouchSda),
                    (18, Role::OledScl, Role::TouchScl),
                    (21, Role::OledRst, Role::LcdRst),
                ],
            ),
        ] {
            for &fem in ALL_FEM_KINDS {
                let bare_claims = bare.active_claims(fem);
                let kit_claims = kit.active_claims(fem);
                let collisions = cross_table_collisions(&bare_claims, &kit_claims);
                let mut summary: Vec<(u8, Role, Role)> = collisions
                    .iter()
                    // Shared common rows are expected to keep the same role
                    // on both variants; only role-changing pins are the
                    // collision caused by choosing one panel kit.
                    .filter(|collision| collision.left != collision.right)
                    .map(|collision| (collision.gpio, collision.left, collision.right))
                    .collect();
                let mut expected = expected.clone();
                // R8 only has the GPIO46 LED/button role on KCT8103L.
                if bare.memory() == Some(MemoryVariant::R8) && fem == FemKind::Kct8103L {
                    expected.push((46, Role::StatusLed, Role::ButtonAux));
                    summary.sort_by_key(|entry| entry.0);
                    expected.sort_by_key(|entry| entry.0);
                }
                assert_eq!(summary, expected, "{bare} vs {kit} / {fem}");
            }
        }
    }

    #[test]
    fn synthetic_duplicate_pin_is_rejected_and_names_both_roles() {
        let claims = [
            Claim {
                gpio: 12,
                role: Role::LcdCs,
                kind: Kind::Output,
            },
            Claim {
                gpio: 12,
                role: Role::RadioCs,
                kind: Kind::Output,
            },
        ];
        let violations = validate_claims(&claims);
        assert_eq!(violations.len(), 1);
        match &violations[0] {
            Violation::DuplicateGpio {
                gpio,
                first,
                second,
            } => {
                assert_eq!(*gpio, 12);
                assert_eq!(*first, Role::LcdCs);
                assert_eq!(*second, Role::RadioCs);
            }
            other => panic!("expected duplicate-GPIO violation, got {other:?}"),
        }
        let text = violations[0].to_string();
        assert!(text.contains("LcdCs"), "{text}");
        assert!(text.contains("RadioCs"), "{text}");
        assert_eq!(
            find_duplicate_gpio(&claims),
            Some((12, Role::LcdCs, Role::RadioCs))
        );
    }

    #[test]
    fn synthetic_gated_duplicate_only_fires_for_the_matching_fem_kind() {
        const BASE: &[Claim] = &[Claim {
            gpio: 12,
            role: Role::LcdCs,
            kind: Kind::Output,
        }];
        const GATED: &[FemClaim] = &[
            FemClaim {
                claim: Claim {
                    gpio: 12,
                    role: Role::RadioCs,
                    kind: Kind::Output,
                },
                gate: FemGate::Only(FemKind::Gc1109),
            },
            FemClaim {
                claim: Claim {
                    gpio: 13,
                    role: Role::RadioMosi,
                    kind: Kind::Output,
                },
                gate: FemGate::Only(FemKind::Kct8103L),
            },
        ];
        const TABLE: BoardTable = BoardTable {
            board: BoardId::TDeckPlus,
            variant: BoardVariant::TDeckPlus,
            claims: BASE,
            fem_claims: GATED,
            known_conflicts: &[],
        };

        assert_eq!(
            find_duplicate_gpio_for(&TABLE, FemKind::Gc1109),
            Some((12, Role::LcdCs, Role::RadioCs))
        );
        assert_eq!(find_duplicate_gpio_for(&TABLE, FemKind::Kct8103L), None);
        assert_eq!(find_duplicate_gpio_for(&TABLE, FemKind::Unknown), None);

        let gc = validate_table_for(&TABLE, FemKind::Gc1109);
        assert_eq!(gc.violations.len(), 1);
        assert!(matches!(
            gc.violations[0],
            Violation::DuplicateGpio {
                gpio: 12,
                first: Role::LcdCs,
                second: Role::RadioCs,
            }
        ));
        assert!(validate_table_for(&TABLE, FemKind::Kct8103L)
            .violations
            .is_empty());
    }

    #[test]
    fn synthetic_output_reserved_and_strap_claims_are_rejected() {
        let claims = [
            Claim {
                gpio: 2,
                role: Role::LcdBacklight,
                kind: Kind::Reserved,
            },
            Claim {
                gpio: 3,
                role: Role::BoardPowerOn,
                kind: Kind::StrapInput,
            },
        ];
        let violations = validate_claims(&claims);
        assert_eq!(violations.len(), 2, "{violations:?}");
        assert!(violations.iter().any(|violation| matches!(
            violation,
            Violation::OutputRoleRestrictedKind {
                gpio: 2,
                role: Role::LcdBacklight,
                kind: Kind::Reserved,
            }
        )));
        assert!(violations.iter().any(|violation| matches!(
            violation,
            Violation::OutputRoleRestrictedKind {
                gpio: 3,
                role: Role::BoardPowerOn,
                kind: Kind::StrapInput,
            }
        )));

        // The same kind is legal for an input role; only output roles are
        // restricted.
        let input_reserved = [Claim {
            gpio: 4,
            role: Role::TouchInt,
            kind: Kind::Reserved,
        }];
        assert!(validate_claims(&input_reserved).is_empty());
    }

    #[test]
    fn r8_verified_pin_delta_is_encoded() {
        let r8_bare = heltec(MemoryVariant::R8, PanelVariant::Bare);
        let r8_tft = heltec(MemoryVariant::R8, PanelVariant::TftKit);

        for &fem in ALL_FEM_KINDS {
            // Vext moved 36 -> 40.
            assert_eq!(r8_bare.gpio_for(Role::VextEn, fem), Some(40));
            assert_eq!(r8_bare.gpio_for(Role::AdcCtrl, fem), None);
            // GNSS enable moved 34 -> 42; reset and standby are removed.
            assert_eq!(r8_bare.gpio_for(Role::GnssEn, fem), Some(42));
            assert_eq!(r8_bare.gpio_for(Role::GnssRst, fem), None);
            assert_eq!(r8_bare.gpio_for(Role::GnssStandby, fem), None);
            assert_eq!(r8_bare.gpio_for(Role::GnssTx, fem), Some(38));
            assert_eq!(r8_bare.gpio_for(Role::GnssRx, fem), Some(39));
            assert_eq!(r8_bare.gpio_for(Role::GnssPps, fem), Some(41));
            // GPIO35 is inside the octal-PSRAM range, so the old R2
            // button/LED role is not claimable on R8.
            for variant in [r8_bare, r8_tft] {
                assert_ne!(variant.gpio_for(Role::ButtonAux, fem), Some(35));
                assert_ne!(variant.gpio_for(Role::StatusLed, fem), Some(35));
            }
        }

        // KCT8103L R8: GPIO46 is the LED (Bare) or button2 (TFT).
        assert_eq!(
            r8_bare.gpio_for(Role::StatusLed, FemKind::Kct8103L),
            Some(46)
        );
        assert_eq!(
            r8_tft.gpio_for(Role::ButtonAux, FemKind::Kct8103L),
            Some(46)
        );

        // R8 TFT display/touch pins (Meshtastic + MeshCore agree).
        for (role, gpio) in [
            (Role::LcdSck, 16),
            (Role::LcdMosi, 15),
            (Role::LcdMiso, 45),
            (Role::LcdCs, 47),
            (Role::LcdDc, 48),
            (Role::LcdRst, 21),
            (Role::LcdBacklight, 44),
            (Role::TouchSda, 17),
            (Role::TouchScl, 18),
            (Role::Buzzer, 4),
        ] {
            assert_eq!(
                r8_tft.gpio_for(role, FemKind::Kct8103L),
                Some(gpio),
                "R8 TFT {role}"
            );
        }
        // R8 Bare has no TFT/buzzer and keeps the OLED on 17/18/21.
        assert_eq!(r8_bare.gpio_for(Role::Buzzer, FemKind::Kct8103L), None);
        assert_eq!(r8_bare.gpio_for(Role::LcdMosi, FemKind::Kct8103L), None);
        assert_eq!(r8_bare.gpio_for(Role::OledSda, FemKind::Kct8103L), Some(17));
        assert_eq!(r8_bare.gpio_for(Role::OledScl, FemKind::Kct8103L), Some(18));
        assert_eq!(r8_bare.gpio_for(Role::OledRst, FemKind::Kct8103L), Some(21));

        // The source disagreements on GPIO21 and GPIO46 are recorded, not
        // silently chosen.
        assert_eq!(r8_tft.table().known_conflicts.len(), 2);
        let gpio21 = r8_tft
            .table()
            .known_conflicts
            .iter()
            .find(|conflict| conflict.gpio == 21)
            .expect("GPIO21 ambiguity missing");
        assert_eq!(gpio21.roles, [Role::LcdRst, Role::TouchRst]);
        assert!(gpio21.reason.contains("MeshCore"));
        assert!(gpio21.reason.contains("Meshtastic"));
        let gpio46 = r8_tft
            .table()
            .known_conflicts
            .iter()
            .find(|conflict| conflict.gpio == 46)
            .expect("GPIO46 ambiguity missing");
        assert_eq!(gpio46.roles, [Role::ButtonAux, Role::StatusLed]);
        assert!(gpio46.reason.contains("MeshCore"));
        assert!(gpio46.reason.contains("Meshtastic"));
    }

    #[test]
    fn fem_identify_aux_pin_is_the_gc1109_cps_line() {
        // One number, one meaning: the identify sequence's companion pin is
        // the same physical line the GC1109 revision uses as FEM CPS.
        assert_eq!(HELTEC_V4_FEM_IDENTIFY_AUX_GPIO, 46);
        for variant in [
            heltec(MemoryVariant::R2, PanelVariant::Bare),
            heltec(MemoryVariant::R2, PanelVariant::TftKit),
            heltec(MemoryVariant::R8, PanelVariant::Bare),
            heltec(MemoryVariant::R8, PanelVariant::TftKit),
        ] {
            assert_eq!(
                variant.gpio_for(Role::FemCps, FemKind::Gc1109),
                Some(HELTEC_V4_FEM_IDENTIFY_AUX_GPIO),
                "{variant}: FemCps must be the identify aux pin"
            );
            // ... and it is not a FEM control line on the other revisions, so
            // the sequence must not depend on the FEM kind having been decided.
            assert_eq!(variant.gpio_for(Role::FemCps, FemKind::Kct8103L), None);
            assert_eq!(variant.gpio_for(Role::FemCps, FemKind::Unknown), None);
            // GPIO5 (the line the probe must never touch) is CTX only on the
            // KCT8103L revision and reserved elsewhere: nothing in the identify
            // sequence may name it.
            assert_eq!(variant.gpio_for(Role::FemCtx, FemKind::Gc1109), None);
            assert_eq!(
                variant.gpio_for(Role::BoardReserved(5), FemKind::Gc1109),
                Some(5)
            );
        }
    }

    #[test]
    fn fem_revision_is_gated_inside_one_table() {
        for variant in [
            heltec(MemoryVariant::R2, PanelVariant::Bare),
            heltec(MemoryVariant::R2, PanelVariant::TftKit),
            heltec(MemoryVariant::R8, PanelVariant::Bare),
            heltec(MemoryVariant::R8, PanelVariant::TftKit),
        ] {
            let gc = variant.active_claims(FemKind::Gc1109);
            assert_single_claim(&gc, 46, Role::FemCps, Kind::StrapInput);
            assert_single_claim(&gc, 5, Role::BoardReserved(5), Kind::Reserved);
            assert_eq!(variant.gpio_for(Role::FemCtx, FemKind::Gc1109), None);

            let kct = variant.active_claims(FemKind::Kct8103L);
            assert_single_claim(&kct, 5, Role::FemCtx, Kind::Output);
            assert_eq!(variant.gpio_for(Role::FemCps, FemKind::Kct8103L), None);
            assert_eq!(
                variant.gpio_for(Role::BoardReserved(5), FemKind::Kct8103L),
                None
            );

            let unknown = variant.active_claims(FemKind::Unknown);
            assert_single_claim(&unknown, 5, Role::BoardReserved(5), Kind::Reserved);
            assert_single_claim(&unknown, 46, Role::BoardReserved(46), Kind::Reserved);
            assert_eq!(variant.gpio_for(Role::FemCps, FemKind::Unknown), None);
            assert_eq!(variant.gpio_for(Role::FemCtx, FemKind::Unknown), None);

            // R8's KCT-only GPIO46 panel role is present only on the correct
            // panel and only for KCT8103L.
            if variant.memory() == Some(MemoryVariant::R8) {
                match variant.panel() {
                    Some(PanelVariant::Bare) => {
                        assert_eq!(
                            variant.gpio_for(Role::StatusLed, FemKind::Kct8103L),
                            Some(46)
                        );
                        assert_eq!(variant.gpio_for(Role::ButtonAux, FemKind::Kct8103L), None);
                    }
                    Some(PanelVariant::TftKit) => {
                        assert_eq!(
                            variant.gpio_for(Role::ButtonAux, FemKind::Kct8103L),
                            Some(46)
                        );
                        assert_eq!(variant.gpio_for(Role::StatusLed, FemKind::Kct8103L), None);
                    }
                    None => unreachable!("R8 is a Heltec variant"),
                }
            }
        }
    }

    // ── GNSS power model ─────────────────────────────────────────────────────

    #[test]
    fn gnss_power_is_always_powered_only_for_boards_with_no_control_lines() {
        assert_eq!(
            gnss_power(BoardVariant::TDeckPlus),
            GnssPower::AlwaysPowered
        );
        for &variant in ALL_BOARD_VARIANTS {
            let no_claims = [Role::GnssEn, Role::GnssRst, Role::GnssStandby]
                .iter()
                .all(|&role| !claims_role(variant, role));
            assert_eq!(
                gnss_power(variant) == GnssPower::AlwaysPowered,
                no_claims,
                "{variant}: a board with no GNSS control line must be AlwaysPowered, \
                 and a board with one must not be"
            );
        }
    }

    #[test]
    fn every_gnss_control_claim_has_a_sourced_level_and_vice_versa() {
        for &variant in ALL_BOARD_VARIANTS {
            let power = gnss_power(variant);
            assert_ne!(
                power,
                GnssPower::Unsourced,
                "{variant}: GNSS control roles are claimed without sourced active \
                 levels — record them in sourced_gnss_lines() (see GnssPowerLines's doc \
                 for the evidence a source must supply)"
            );
            let lines = power.lines();
            for role in [Role::GnssEn, Role::GnssRst, Role::GnssStandby] {
                let claimed = claims_role(variant, role);
                let modelled = match (lines, role) {
                    (Some(_), Role::GnssEn) => true,
                    (Some(l), Role::GnssRst) => l.reset.is_some(),
                    (Some(l), Role::GnssStandby) => l.standby.is_some(),
                    _ => false,
                };
                assert_eq!(
                    claimed, modelled,
                    "{variant}: {role:?} is claimed={claimed} but modelled={modelled}"
                );
            }
        }
    }

    #[test]
    fn heltec_gnss_levels_are_pinned_to_their_sourced_polarities() {
        // Pinned so a silent "simplification" cannot re-assume a polarity. If
        // one of these must change, the evidence in `GnssPowerLines`'s doc has
        // changed too: re-source it rather than editing the expectation.
        let r2 = GnssPowerLines {
            enable: ActiveLevel::Low,
            reset: Some(ActiveLevel::Low),
            standby: Some(ActiveLevel::Low),
        };
        for &variant in &[
            heltec(MemoryVariant::R2, PanelVariant::Bare),
            heltec(MemoryVariant::R2, PanelVariant::TftKit),
        ] {
            assert_eq!(gnss_power(variant), GnssPower::Controlled(r2), "{variant}");
        }

        let r8 = GnssPowerLines {
            enable: ActiveLevel::Low,
            reset: None,
            standby: None,
        };
        for &variant in &[
            heltec(MemoryVariant::R8, PanelVariant::Bare),
            heltec(MemoryVariant::R8, PanelVariant::TftKit),
        ] {
            assert_eq!(gnss_power(variant), GnssPower::Controlled(r8), "{variant}");
        }
    }

    #[test]
    fn gnss_power_fails_closed_without_sourced_levels() {
        // This is the branch a newly added board lands in when it claims GNSS
        // control roles but records no polarity: the firmware must drive
        // nothing (see `firmware_core::gnss_power`).
        assert_eq!(gnss_power_decision(true, None), GnssPower::Unsourced);
        assert_eq!(
            gnss_power_decision(true, Some(HELTEC_V4_R2_GNSS_POWER)),
            GnssPower::Controlled(HELTEC_V4_R2_GNSS_POWER)
        );
        // No claim: never driven, whatever levels happen to be on file.
        assert_eq!(
            gnss_power_decision(false, Some(HELTEC_V4_R2_GNSS_POWER)),
            GnssPower::AlwaysPowered
        );
        assert_eq!(GnssPower::Unsourced.lines(), None);
        assert_eq!(GnssPower::AlwaysPowered.lines(), None);
        assert!(GnssPower::Unsourced.as_str().contains("fail-closed"));
    }

    #[test]
    fn active_level_helpers_track_the_declared_sense() {
        assert!(!ActiveLevel::Low.asserted());
        assert!(ActiveLevel::Low.deasserted());
        assert!(ActiveLevel::High.asserted());
        assert!(!ActiveLevel::High.deasserted());
        assert_eq!(ActiveLevel::Low.as_str(), "active-low");
        assert_eq!(ActiveLevel::High.as_str(), "active-high");
    }

    #[test]
    fn r8_octal_psram_pins_are_reserved_and_displace_their_r2_roles() {
        for &variant in &[
            heltec(MemoryVariant::R8, PanelVariant::Bare),
            heltec(MemoryVariant::R8, PanelVariant::TftKit),
        ] {
            for &fem in ALL_FEM_KINDS {
                let active = variant.active_claims(fem);
                for gpio in 33..=37 {
                    assert_single_claim(&active, gpio, Role::BoardReserved(gpio), Kind::Reserved);
                }
                if variant.panel() == Some(PanelVariant::TftKit) {
                    assert_eq!(variant.gpio_for(Role::LcdMosi, fem), Some(15));
                } else {
                    assert_eq!(variant.gpio_for(Role::LcdMosi, fem), None);
                }
                assert_eq!(variant.gpio_for(Role::GnssEn, fem), Some(42));
                assert_ne!(variant.gpio_for(Role::ButtonAux, fem), Some(35));
                assert_ne!(variant.gpio_for(Role::StatusLed, fem), Some(35));
                assert_eq!(variant.gpio_for(Role::VextEn, fem), Some(40));
                assert_eq!(variant.gpio_for(Role::AdcCtrl, fem), None);
            }
        }

        let r2_kit = heltec(MemoryVariant::R2, PanelVariant::TftKit);
        assert_eq!(r2_kit.gpio_for(Role::LcdMosi, FemKind::Kct8103L), Some(33));
        assert_eq!(r2_kit.gpio_for(Role::GnssEn, FemKind::Kct8103L), Some(34));
        assert_eq!(
            r2_kit.gpio_for(Role::ButtonAux, FemKind::Kct8103L),
            Some(35)
        );
        assert_eq!(r2_kit.gpio_for(Role::VextEn, FemKind::Kct8103L), Some(36));
        assert_eq!(r2_kit.gpio_for(Role::AdcCtrl, FemKind::Kct8103L), Some(37));

        let r2_bare = heltec(MemoryVariant::R2, PanelVariant::Bare);
        assert_eq!(
            r2_bare.gpio_for(Role::StatusLed, FemKind::Kct8103L),
            Some(35)
        );
        assert_eq!(r2_bare.gpio_for(Role::ButtonAux, FemKind::Kct8103L), None);
    }

    #[test]
    fn axes_are_independent() {
        let r2_bare = heltec(MemoryVariant::R2, PanelVariant::Bare);
        let r2_tft = heltec(MemoryVariant::R2, PanelVariant::TftKit);
        let r8_bare = heltec(MemoryVariant::R8, PanelVariant::Bare);
        let r8_tft = heltec(MemoryVariant::R8, PanelVariant::TftKit);

        assert_eq!(r2_bare.board_id(), BoardId::HeltecV4);
        assert_eq!(r2_bare.memory(), Some(MemoryVariant::R2));
        assert_eq!(r2_bare.panel(), Some(PanelVariant::Bare));
        assert_eq!(r8_tft.memory(), Some(MemoryVariant::R8));
        assert_eq!(r8_tft.panel(), Some(PanelVariant::TftKit));
        assert_eq!(BoardVariant::TDeckPlus.memory(), None);
        assert_eq!(BoardVariant::TDeckPlus.panel(), None);

        // Panel does not change memory facts; memory does not change the FEM
        // axis (FEM is runtime, not part of BoardVariant).
        assert_eq!(r2_bare.profile(), r2_tft.profile());
        assert_eq!(r8_bare.profile(), r8_tft.profile());
        assert_eq!(r2_bare.profile().memory, Some(MemoryVariant::R2));
        assert_eq!(r8_tft.profile().memory, Some(MemoryVariant::R8));

        // Text entry is a board fact, not an axis: panel changes whether it
        // can be presented, never which method the board has.
        assert_eq!(r2_bare.profile().text_entry, r2_tft.profile().text_entry);
        assert_eq!(r8_bare.profile().text_entry, r8_tft.profile().text_entry);
    }

    /// ADR-0016 D6 made text entry a first-class board fact. This pins the
    /// three answers its table names: T-Deck = physical keyboard, Heltec TFT
    /// kit = on-screen keyboard, bare Heltec OLED = neither (no Slint UI).
    ///
    /// The profile field is the board-family fact; [`BoardVariant::text_entry`]
    /// is the per-variant capability a build can present. They may differ only
    /// for the bare panel, and that case is asserted explicitly rather than
    /// left to a reader.
    #[test]
    fn text_entry_is_a_first_class_board_fact() {
        assert_eq!(ALL_TEXT_ENTRIES.len(), 2);
        assert_eq!(TextEntry::PhysicalKeyboard.as_str(), "PhysicalKeyboard");
        assert_eq!(TextEntry::OnScreen.as_str(), "OnScreen");
        assert_eq!(TextEntry::PhysicalKeyboard.to_string(), "PhysicalKeyboard");
        assert_eq!(TextEntry::OnScreen.to_string(), "OnScreen");
        assert_eq!(TextEntry::PhysicalKeyboard.key(), 1);
        assert_eq!(TextEntry::OnScreen.key(), 2);
        assert_ne!(TextEntry::PhysicalKeyboard.key(), TextEntry::OnScreen.key());
        for &entry in ALL_TEXT_ENTRIES {
            assert!(ALL_TEXT_ENTRIES.contains(&entry));
        }

        // The board-family declaration (BoardProfile::text_entry).
        assert_eq!(
            BoardVariant::TDeckPlus.profile().text_entry,
            TextEntry::PhysicalKeyboard
        );
        for memory in ALL_MEMORY_VARIANTS {
            assert_eq!(
                heltec(*memory, PanelVariant::TftKit).profile().text_entry,
                TextEntry::OnScreen
            );
            assert_eq!(
                heltec(*memory, PanelVariant::Bare).profile().text_entry,
                TextEntry::OnScreen,
                "a Heltec has no keyboard in any configuration"
            );
        }

        // The per-variant answer a build can present (BoardVariant::text_entry).
        assert_eq!(
            BoardVariant::TDeckPlus.text_entry(),
            Some(TextEntry::PhysicalKeyboard)
        );
        for memory in ALL_MEMORY_VARIANTS {
            assert_eq!(
                heltec(*memory, PanelVariant::TftKit).text_entry(),
                Some(TextEntry::OnScreen)
            );
            assert_eq!(
                heltec(*memory, PanelVariant::Bare).text_entry(),
                None,
                "the bare OLED has no Slint UI to draw an on-screen keyboard into"
            );
        }

        for &variant in ALL_BOARD_VARIANTS {
            assert!(ALL_TEXT_ENTRIES.contains(&variant.profile().text_entry));
            match variant.text_entry() {
                Some(entry) => {
                    assert_eq!(
                        entry,
                        variant.profile().text_entry,
                        "{variant}: a variant with a text-entry surface must agree with its profile"
                    );
                    // Both implemented methods need a UI to draw into, and a
                    // touch controller to drive it when there is no keyboard.
                    assert!(variant.panel_profile().is_some(), "{variant}");
                    assert!(variant
                        .gpio_for(Role::TouchSda, FemKind::Kct8103L)
                        .is_some());
                    assert!(variant
                        .gpio_for(Role::TouchScl, FemKind::Kct8103L)
                        .is_some());
                    if entry == TextEntry::PhysicalKeyboard {
                        assert_eq!(variant.board_id(), BoardId::TDeckPlus);
                    } else {
                        assert_eq!(variant.board_id(), BoardId::HeltecV4);
                    }
                }
                None => {
                    assert_eq!(variant.board_id(), BoardId::HeltecV4);
                    assert_eq!(variant.panel(), Some(PanelVariant::Bare));
                    assert!(variant.panel_profile().is_none());
                }
            }
        }
    }

    #[test]
    fn panel_profiles_pin_the_measured_and_inherited_values() {
        // T-Deck: the exact values `firmware/src/ui/display.rs` shipped before
        // this profile existed. A change here is a panel change, not a refactor.
        let tdeck = BoardVariant::TDeckPlus.panel_profile().unwrap();
        assert_eq!((tdeck.native_width, tdeck.native_height), (240, 320));
        assert_eq!(tdeck.logical_size(), (320, 240));
        assert_eq!(tdeck.rotation, PanelRotation::Deg90);
        assert_eq!(tdeck.color_order, PanelColorOrder::Rgb);
        assert_eq!(tdeck.inversion, PanelInversion::Inverted);
        assert_eq!((tdeck.offset_x, tdeck.offset_y), (0, 0));
        assert_eq!(tdeck.spi_baud_hz, 40_000_000);
        assert_eq!(tdeck.backlight, PanelBacklightMode::Pwm);

        // Heltec V4 TFT kit: measured on the owner's V4.3 board. Both boards
        // need Inverted (see the chain on HELTEC_V4_TFT_KIT_PANEL); colour
        // order stays Rgb because a channel swap would map red to blue, not to
        // cyan. The inversion values themselves are pinned by
        // `panel_inversion_values_are_measured_facts` below.
        for memory in ALL_MEMORY_VARIANTS {
            let kit = heltec(*memory, PanelVariant::TftKit)
                .panel_profile()
                .expect("TFT kit has a panel profile");
            assert_eq!((kit.native_width, kit.native_height), (240, 320));
            assert_eq!(kit.logical_size(), (320, 240));
            assert_eq!(kit.rotation, PanelRotation::Deg90);
            assert_eq!(kit.color_order, PanelColorOrder::Rgb);
            assert_eq!(kit.inversion, PanelInversion::Inverted);
            assert_eq!((kit.offset_x, kit.offset_y), (0, 0));
            assert_eq!(kit.spi_baud_hz, 40_000_000);
            assert_eq!(kit.backlight, PanelBacklightMode::Digital);
        }

        // The bare OLED is not the ST7789 UI panel.
        assert_eq!(
            heltec(MemoryVariant::R2, PanelVariant::Bare).panel_profile(),
            None
        );
    }

    /// Both panels' inversion values are **measured hardware facts**, not
    /// defaults and not a shared "obvious" constant, so they are pinned on
    /// their own: an edit that flips one to cure a colour symptom has to
    /// delete a test whose comment says what it is overriding.
    ///
    /// They agree today. That is a coincidence of two independent
    /// measurements, not an inheritance: see the chain recorded on
    /// [`HELTEC_V4_TFT_KIT_PANEL`] — an earlier revision of this table read
    /// the same probe run as proof of `Normal` because it assumed the probe
    /// had driven `Inverted`.
    #[test]
    fn panel_inversion_values_are_measured_facts() {
        assert_eq!(
            T_DECK_PLUS_PANEL.inversion,
            PanelInversion::Inverted,
            "T-Deck Plus ST7789V2 needs INVON; measured, see \
             docs/hil-real-mesh-procedure.md §M"
        );
        assert_eq!(
            HELTEC_V4_TFT_KIT_PANEL.inversion,
            PanelInversion::Inverted,
            "Heltec V4 TFT kit needs INVON: the probe ran at mipidsi's default \
             Normal (INVOFF) and the panel rendered complements, so the panel's \
             own polarity is inverted — the same setting as the T-Deck"
        );
        assert_eq!(
            T_DECK_PLUS_PANEL.inversion, HELTEC_V4_TFT_KIT_PANEL.inversion,
            "these agree today, but each is an independent measurement; if one \
             changes, re-measure that panel rather than copying the other"
        );

        // …and the driver must actually receive them through the variant
        // lookup, not just from the bare constants.
        assert_eq!(
            BoardVariant::TDeckPlus
                .panel_profile()
                .expect("T-Deck has a panel profile")
                .inversion,
            PanelInversion::Inverted
        );
        for memory in ALL_MEMORY_VARIANTS {
            assert_eq!(
                heltec(*memory, PanelVariant::TftKit)
                    .panel_profile()
                    .expect("TFT kit has a panel profile")
                    .inversion,
                PanelInversion::Inverted
            );
        }
    }

    /// The probe prints these spellings verbatim, so they are part of the log
    /// contract rather than an internal detail.
    #[test]
    fn panel_facts_have_stable_probe_spellings() {
        assert_eq!(PanelInversion::Normal.as_str(), "Normal");
        assert_eq!(PanelInversion::Inverted.as_str(), "Inverted");
        assert_eq!(PanelColorOrder::Rgb.as_str(), "Rgb");
        assert_eq!(PanelColorOrder::Bgr.as_str(), "Bgr");
    }

    #[test]
    fn board_profiles_match_the_verified_memory_facts() {
        let tdeck = BoardVariant::TDeckPlus.profile();
        assert_eq!(tdeck.board, BoardId::TDeckPlus);
        assert_eq!(tdeck.memory, None);
        assert_eq!(tdeck.flash_mb, 16);
        assert_eq!(
            tdeck.psram,
            Some(PsramProfile {
                size_mb: 8,
                mode: PsramMode::Octal,
            })
        );
        assert!(!tdeck.has_fem_pa_path());
        assert_eq!(tdeck.text_entry, TextEntry::PhysicalKeyboard);
        assert_eq!(tdeck.radio_tcxo, TcxoVoltage::V1_6);
        assert_eq!(tdeck.antenna_power_dbm, 22);

        let r2 = MemoryVariant::R2.profile();
        assert_eq!(r2.board, BoardId::HeltecV4);
        assert_eq!(r2.memory, Some(MemoryVariant::R2));
        assert_eq!(r2.flash_mb, 16);
        assert_eq!(
            r2.psram,
            Some(PsramProfile {
                size_mb: 2,
                mode: PsramMode::Quad,
            })
        );
        assert!(r2.has_fem_pa_path());
        assert_eq!(r2.text_entry, TextEntry::OnScreen);
        assert_eq!(r2.radio_tcxo, TcxoVoltage::V1_8);
        assert_eq!(r2.antenna_power_dbm, 22);

        let r8 = MemoryVariant::R8.profile();
        assert_eq!(r8.board, BoardId::HeltecV4);
        assert_eq!(r8.memory, Some(MemoryVariant::R8));
        assert_eq!(r8.flash_mb, 16);
        assert_eq!(
            r8.psram,
            Some(PsramProfile {
                size_mb: 8,
                mode: PsramMode::Octal,
            })
        );
        assert!(r8.has_fem_pa_path());
        assert_eq!(r8.text_entry, TextEntry::OnScreen);
        assert_eq!(r8.radio_tcxo, TcxoVoltage::V1_8);
        assert_eq!(r8.antenna_power_dbm, 22);

        for &board in ALL_BOARD_IDS {
            for &variant in board.variants() {
                assert_eq!(variant.board_id(), board);
                assert_eq!(variant.profile(), variant.profile());
            }
        }
    }

    #[test]
    fn checked_radio_dbm_refuses_disabled_and_unknown() {
        for &kind in ALL_FEM_KINDS {
            for requested in [0u8, 9, 11, 22] {
                assert!(
                    checked_radio_dbm(requested, kind, FemMode::Disabled).is_err(),
                    "{kind} / Disabled must refuse {requested} dBm"
                );
            }
        }

        let boost = FemMode::pa_boost_28(BoostSupply::OneAmpPlus, AntennaState::Attached);
        for mode in [
            FemMode::Disabled,
            FemMode::RxOnly,
            FemMode::Bypass,
            FemMode::Pa22,
            boost,
        ] {
            assert_eq!(mode.resolve(FemKind::Unknown), FemMode::Disabled);
            for requested in [0u8, 9, 11, 22] {
                assert!(
                    checked_radio_dbm(requested, FemKind::Unknown, mode).is_err(),
                    "Unknown / {mode:?} must fail closed for {requested} dBm"
                );
            }
        }
    }

    #[test]
    fn rx_only_refuses_tx_but_stays_resolved_for_a_known_fem() {
        for &kind in ALL_FEM_KINDS {
            let expected = if kind.is_known() {
                FemMode::RxOnly
            } else {
                FemMode::Disabled
            };
            assert_eq!(FemMode::RxOnly.resolve(kind), expected);
            assert!(FemMode::RxOnly.is_rx_only());
            assert!(!FemMode::RxOnly.is_tx_capable());
            for requested in [0u8, 9, 11, 22] {
                assert!(
                    checked_radio_dbm(requested, kind, FemMode::RxOnly).is_err(),
                    "{kind} / RxOnly must refuse {requested} dBm"
                );
            }
            assert!(radio_dbm_for_antenna(22, kind, FemMode::RxOnly).is_err());
        }
    }

    #[test]
    fn antenna_power_conversion_agrees_with_the_clamp_validator() {
        // The board fact is the desired antenna power, identical on every
        // current board; it is not the radio drive.
        for profile in [
            T_DECK_PLUS_PROFILE,
            HELTEC_V4_R2_PROFILE,
            HELTEC_V4_R8_PROFILE,
        ] {
            assert_eq!(profile.antenna_power_dbm, 22);
        }

        let cases = [
            (FemKind::Gc1109, FemMode::Bypass, 22),
            (FemKind::Kct8103L, FemMode::Bypass, 22),
            (FemKind::Gc1109, FemMode::Pa22, 11),
            (FemKind::Kct8103L, FemMode::Pa22, 9),
        ];
        for (kind, mode, expected_radio_dbm) in cases {
            let radio_dbm = radio_dbm_for_antenna(22, kind, mode)
                .expect("the board's 22 dBm antenna target must map through a known FEM");
            assert_eq!(radio_dbm, expected_radio_dbm, "{kind} / {mode:?}");
            // Agreement in the strict direction: the converted value is
            // exactly what the validator accepts, and one dB more is refused.
            assert_eq!(checked_radio_dbm(radio_dbm, kind, mode), Ok(radio_dbm));
            assert!(
                checked_radio_dbm(radio_dbm + 1, kind, mode).is_err(),
                "{kind} / {mode:?}: one dB above the converted drive must be refused"
            );
        }

        // The profile method delegates to the same conversion.
        assert_eq!(
            HELTEC_V4_R2_PROFILE.radio_dbm_for_antenna(FemKind::Kct8103L, FemMode::Pa22),
            Ok(9)
        );
        assert_eq!(
            HELTEC_V4_R8_PROFILE.radio_dbm_for_antenna(FemKind::Gc1109, FemMode::Pa22),
            Ok(11)
        );
        assert_eq!(
            T_DECK_PLUS_PROFILE.radio_dbm_for_antenna(FemKind::Gc1109, FemMode::Bypass),
            Ok(22)
        );
    }

    /// The Heltec V4.3 production TX pair: 22 dBm at the antenna through the
    /// KCT8103L PA. This pair must be **usable**, not refused: the converter
    /// maps it to the PA-safe 9 dBm drive, the validator accepts that drive,
    /// and the validator still refuses the 22 dBm antenna figure requested
    /// directly at the radio. Those last two facts are what keep the converter
    /// load-bearing rather than a decorative second name for the same number.
    #[test]
    fn pa22_kct8103l_is_the_usable_production_power_pair() {
        for profile in [HELTEC_V4_R2_PROFILE, HELTEC_V4_R8_PROFILE] {
            assert_eq!(profile.antenna_power_dbm, 22);
            let converted = profile
                .radio_dbm_for_antenna(FemKind::Kct8103L, FemMode::Pa22)
                .expect("Pa22 + KCT8103L is the production pair and must map to a radio drive");
            assert_eq!(converted, 9, "22 - 13 dB KCT8103L gain");
            assert_ne!(converted, profile.antenna_power_dbm);

            // Every radio drive up to the clamp is usable; one dB more is not.
            for dbm in 0..=9u8 {
                assert_eq!(
                    profile.checked_radio_dbm(dbm, FemKind::Kct8103L, FemMode::Pa22),
                    Ok(dbm),
                    "KCT8103L / Pa22 must accept {dbm} dBm at the radio"
                );
            }
            for dbm in 10..=22u8 {
                assert!(
                    profile
                        .checked_radio_dbm(dbm, FemKind::Kct8103L, FemMode::Pa22)
                        .is_err(),
                    "KCT8103L / Pa22 must refuse {dbm} dBm at the radio"
                );
            }

            // Requesting the antenna figure directly at the radio still fails
            // validation: the converter and the validator remain distinct.
            assert_eq!(
                profile.checked_radio_dbm(22, FemKind::Kct8103L, FemMode::Pa22),
                Err(RadioClampError::ExceedsClamp {
                    requested: 22,
                    clamp_dbm: 9,
                    kind: FemKind::Kct8103L,
                    mode: FemMode::Pa22,
                })
            );
        }
    }

    #[test]
    fn checked_radio_dbm_accepts_bypass_and_clamps_each_pa22_path() {
        for &kind in &[FemKind::Gc1109, FemKind::Kct8103L] {
            assert_eq!(checked_radio_dbm(22, kind, FemMode::Bypass), Ok(22));
            assert_eq!(checked_radio_dbm(0, kind, FemMode::Bypass), Ok(0));
            assert_eq!(
                checked_radio_dbm(23, kind, FemMode::Bypass),
                Err(RadioClampError::AboveRadioMax { requested: 23 })
            );
        }

        // GC1109 PA22: 22 - 11 = 11 dBm input ceiling.
        assert_eq!(
            checked_radio_dbm(11, FemKind::Gc1109, FemMode::Pa22),
            Ok(11)
        );
        assert_eq!(FemKind::Gc1109.pa22_clamp_dbm(), Some(11));
        assert_eq!(FemKind::Gc1109.gain_db(), Some(11));
        assert_eq!(
            checked_radio_dbm(12, FemKind::Gc1109, FemMode::Pa22),
            Err(RadioClampError::ExceedsClamp {
                requested: 12,
                clamp_dbm: 11,
                kind: FemKind::Gc1109,
                mode: FemMode::Pa22,
            })
        );
        assert!(checked_radio_dbm(22, FemKind::Gc1109, FemMode::Pa22).is_err());

        // KCT8103L PA22: 22 - 13 = 9 dBm input ceiling.
        assert_eq!(
            checked_radio_dbm(9, FemKind::Kct8103L, FemMode::Pa22),
            Ok(9)
        );
        assert_eq!(FemKind::Kct8103L.pa22_clamp_dbm(), Some(9));
        assert_eq!(FemKind::Kct8103L.gain_db(), Some(13));
        assert!(checked_radio_dbm(10, FemKind::Kct8103L, FemMode::Pa22).is_err());
        assert!(checked_radio_dbm(22, FemKind::Kct8103L, FemMode::Pa22).is_err());

        // Unknown never picks a gain, even when the requested mode is Pa22.
        assert!(checked_radio_dbm(9, FemKind::Unknown, FemMode::Pa22).is_err());
        assert!(checked_radio_dbm(11, FemKind::Unknown, FemMode::Pa22).is_err());
    }

    #[test]
    fn checked_radio_dbm_boost_28_is_opt_in_and_kind_aware() {
        let boost = FemMode::pa_boost_28(BoostSupply::OneAmpPlus, AntennaState::Attached);
        assert!(boost.is_pa_boost_28());
        assert_eq!(FemKind::Gc1109.pa_boost_28_radio_dbm(), Some(21));
        assert_eq!(FemKind::Kct8103L.pa_boost_28_radio_dbm(), Some(21));

        assert_eq!(checked_radio_dbm(21, FemKind::Gc1109, boost), Ok(21));
        assert!(checked_radio_dbm(22, FemKind::Gc1109, boost).is_err());
        assert_eq!(checked_radio_dbm(21, FemKind::Kct8103L, boost), Ok(21));
        assert!(checked_radio_dbm(22, FemKind::Kct8103L, boost).is_err());
        assert!(checked_radio_dbm(0, FemKind::Unknown, boost).is_err());
    }

    #[test]
    fn board_profiles_feed_the_same_radio_rule() {
        let tdeck = BoardVariant::TDeckPlus.profile();
        assert_eq!(
            tdeck.checked_radio_dbm(22, FemKind::Gc1109, FemMode::Bypass),
            Ok(22)
        );

        let r2 = MemoryVariant::R2.profile();
        assert_eq!(
            r2.checked_radio_dbm(11, FemKind::Gc1109, FemMode::Pa22),
            Ok(11)
        );
        assert!(r2
            .checked_radio_dbm(22, FemKind::Gc1109, FemMode::Pa22)
            .is_err());
        assert!(r2
            .checked_radio_dbm(0, FemKind::Unknown, FemMode::Bypass)
            .is_err());

        let r8 = MemoryVariant::R8.profile();
        assert_eq!(
            r8.checked_radio_dbm(9, FemKind::Kct8103L, FemMode::Pa22),
            Ok(9)
        );
        let boost = FemMode::pa_boost_28(BoostSupply::OneAmpPlus, AntennaState::Attached);
        assert_eq!(r8.checked_radio_dbm(21, FemKind::Kct8103L, boost), Ok(21));
    }

    #[test]
    fn table_printer_includes_conditional_rows_and_conflicts() {
        let tdeck = format_table(BoardVariant::TDeckPlus.table());
        assert!(tdeck.contains("T-Deck Plus"));
        assert!(tdeck.contains("GPIO"));
        for claim in BoardVariant::TDeckPlus.claims() {
            assert!(
                tdeck.contains(&claim.role.to_string()),
                "printer omitted role {}:\n{tdeck}",
                claim.role
            );
        }
        assert!(tdeck.contains("Known hardware conflicts"));

        let r8_tft = format_table(heltec(MemoryVariant::R8, PanelVariant::TftKit).table());
        assert!(r8_tft.contains("FEM-conditional"));
        assert!(r8_tft.contains("only GC1109"));
        assert!(r8_tft.contains("only KCT8103L"));
        assert!(r8_tft.contains("only Unknown"));
        assert!(r8_tft.contains("GPIO21"));
        assert!(r8_tft.contains("MeshCore"));
    }
}
