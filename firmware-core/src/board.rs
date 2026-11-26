// SPDX-License-Identifier: GPL-3.0-only
//! Compile-time board pin claims and non-pin board facts.
//!
//! This module is deliberately pure data plus pure functions: it has no
//! `esp-idf-hal` types, no clock/GPIO access, and no firmware consumers yet.
//! Its job is to make pin misuse *unrepresentable* before the first driver is
//! ported onto the board abstraction:
//!
//! - one authoritative claim table per [`BoardVariant`];
//! - every claimed GPIO has a single [`Role`];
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
//! - Heltec V4 Bare (SSD1306) and TFT-kit (ST7789 + CHSC6x) are separate
//!   variants. GPIO17/18/21 are OLED SDA/SCL/reset on Bare and LCD
//!   SCK/reset/backlight on TftKit; neither table has an internal duplicate,
//!   and [`cross_table_collisions`] makes the variant-selection collision
//!   explicit.
//! - Heltec V4 R8 octal PSRAM electrically occupies GPIO33-37. Those pins are
//!   `Reserved` rows in the R8 tables; the peripheral roles they displace
//!   (LCD MOSI 33, GNSS enable 34, kit key 35, Vext 36, ADC divider enable 37)
//!   are intentionally absent rather than duplicated.
//! - The GC1109 FEM revision drives CTX from SX1262 DIO2, leaving GPIO5
//!   `Reserved`; the KCT8103L revision drives CTX from GPIO5 and takes CPS
//!   from DIO2, so GPIO46 is not a FEM line there.
//!
//! Pin numbers are from the hardware review supplied with this change (cross-
//! checked against the T-Deck firmware's existing radio/GPS/battery pin notes
//! and the upstream Heltec/Meshtastic/MeshCore descriptions). Where upstream
//! sources disagree, the review's table wins and the disagreement is called
//! out at the relevant row or in this module's comments.

use std::fmt;

/// Absolute ceiling of the SX1262 radio's own PA, before any external FEM.
pub const RADIO_MAX_DBM: u8 = 22;

/// A board identity. Memory/FEM revisions get their own id because they
/// change pin reservations and/or RF limits, not merely branding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoardId {
    /// LilyGo T-Deck Plus: ESP32-S3, 16 MB flash, 8 MB octal PSRAM.
    TDeckPlus,
    /// Heltec WiFi LoRa 32 V4 R2: 16 MB flash, 2 MB quad PSRAM, GC1109 FEM.
    HeltecV4R2,
    /// Heltec WiFi LoRa 32 V4 R8: 16 MB flash, 8 MB octal PSRAM, KCT8103L
    /// FEM. Octal PSRAM permanently reserves GPIO33-37.
    HeltecV4R8,
}

/// Every board id, in table order. Useful for exhaustive host tests.
pub const ALL_BOARD_IDS: &[BoardId] =
    &[BoardId::TDeckPlus, BoardId::HeltecV4R2, BoardId::HeltecV4R8];

/// A concrete pin-table variant. Heltec boards have two display/touch kits;
/// the T-Deck has a single variant. The board id is part of the variant
/// because R2/R8 pin reservations differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoardVariant {
    /// LilyGo T-Deck Plus (single variant).
    TDeckPlus,
    /// Heltec V4 R2 with the bare SSD1306 OLED.
    HeltecV4R2Bare,
    /// Heltec V4 R2 with the ST7789 LCD + CHSC6x touch kit.
    HeltecV4R2TftKit,
    /// Heltec V4 R8 with the bare SSD1306 OLED.
    HeltecV4R8Bare,
    /// Heltec V4 R8 with the ST7789 LCD + CHSC6x touch kit.
    HeltecV4R8TftKit,
}

/// Every board variant, in table order. Useful for exhaustive host tests.
pub const ALL_BOARD_VARIANTS: &[BoardVariant] = &[
    BoardVariant::TDeckPlus,
    BoardVariant::HeltecV4R2Bare,
    BoardVariant::HeltecV4R2TftKit,
    BoardVariant::HeltecV4R8Bare,
    BoardVariant::HeltecV4R8TftKit,
];

const T_DECK_VARIANTS: &[BoardVariant] = &[BoardVariant::TDeckPlus];
const HELTEC_R2_VARIANTS: &[BoardVariant] =
    &[BoardVariant::HeltecV4R2Bare, BoardVariant::HeltecV4R2TftKit];
const HELTEC_R8_VARIANTS: &[BoardVariant] =
    &[BoardVariant::HeltecV4R8Bare, BoardVariant::HeltecV4R8TftKit];

impl BoardId {
    /// Every pin-table variant that can exist for this board id.
    pub const fn variants(self) -> &'static [BoardVariant] {
        match self {
            Self::TDeckPlus => T_DECK_VARIANTS,
            Self::HeltecV4R2 => HELTEC_R2_VARIANTS,
            Self::HeltecV4R8 => HELTEC_R8_VARIANTS,
        }
    }

    /// Non-pin facts for this board id.
    pub const fn profile(self) -> &'static BoardProfile {
        match self {
            Self::TDeckPlus => &T_DECK_PLUS_PROFILE,
            Self::HeltecV4R2 => &HELTEC_V4_R2_PROFILE,
            Self::HeltecV4R8 => &HELTEC_V4_R8_PROFILE,
        }
    }
}

impl fmt::Display for BoardId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::TDeckPlus => "T-Deck Plus",
            Self::HeltecV4R2 => "Heltec V4 R2",
            Self::HeltecV4R8 => "Heltec V4 R8",
        };
        f.write_str(name)
    }
}

impl BoardVariant {
    /// The board id this variant belongs to.
    pub const fn board_id(self) -> BoardId {
        match self {
            Self::TDeckPlus => BoardId::TDeckPlus,
            Self::HeltecV4R2Bare | Self::HeltecV4R2TftKit => BoardId::HeltecV4R2,
            Self::HeltecV4R8Bare | Self::HeltecV4R8TftKit => BoardId::HeltecV4R8,
        }
    }

    /// Non-pin facts for this variant's board id.
    pub const fn profile(self) -> &'static BoardProfile {
        self.board_id().profile()
    }

    /// The authoritative claim table for this variant.
    pub const fn table(self) -> &'static BoardTable {
        match self {
            Self::TDeckPlus => &T_DECK_PLUS_TABLE,
            Self::HeltecV4R2Bare => &HELTEC_V4_R2_BARE_TABLE,
            Self::HeltecV4R2TftKit => &HELTEC_V4_R2_TFT_KIT_TABLE,
            Self::HeltecV4R8Bare => &HELTEC_V4_R8_BARE_TABLE,
            Self::HeltecV4R8TftKit => &HELTEC_V4_R8_TFT_KIT_TABLE,
        }
    }

    /// Shorthand for `self.table().claims`.
    pub const fn claims(self) -> &'static [Claim] {
        self.table().claims
    }

    /// The GPIO claimed by `role` on this variant, if any.
    pub const fn gpio_for(self, role: Role) -> Option<u8> {
        role_gpio(self.claims(), role)
    }

    /// Validate this variant's table, separating declared hardware conflicts
    /// from new violations.
    pub fn validate(self) -> ValidationReport {
        self.table().validate()
    }
}

impl fmt::Display for BoardVariant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::TDeckPlus => "T-Deck Plus",
            Self::HeltecV4R2Bare => "Heltec V4 R2 Bare (SSD1306)",
            Self::HeltecV4R2TftKit => "Heltec V4 R2 TftKit (ST7789 + CHSC6x)",
            Self::HeltecV4R8Bare => "Heltec V4 R8 Bare (SSD1306)",
            Self::HeltecV4R8TftKit => "Heltec V4 R8 TftKit (ST7789 + CHSC6x)",
        };
        f.write_str(name)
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
    /// Secondary/kit button (Heltec GPIO35).
    ButtonAux,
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

/// The first duplicate GPIO pair in a table, for `const`-context checks.
///
/// This deliberately finds *any* duplicate, including a declared hardware
/// conflict. [`BoardTable::validate`] is the higher-level API that separates
/// declared conflicts from real violations.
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

/// `true` when an output role is mislabelled as a strap or board-owned pin.
pub const fn output_kind_violation(claim: &Claim) -> bool {
    claim.role.is_output() && claim.kind.is_restricted_for_output()
}

/// `const` role-to-GPIO lookup within one claim table.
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

/// All claims in `claims` on `gpio`, including board-reserved rows.
pub fn claims_on_gpio(claims: &[Claim], gpio: u8) -> impl Iterator<Item = &Claim> {
    claims.iter().filter(move |claim| claim.gpio == gpio)
}

/// A hardware conflict that is known and deliberately represented by two
/// roles on the same GPIO. It is still reported by [`validate_claims`], but
/// [`BoardTable::validate`] moves it into `documented_conflicts`.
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

/// Complete validation output for one table: new violations and known,
/// deliberately encoded hardware conflicts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationReport {
    pub variant: BoardVariant,
    pub violations: Vec<Violation>,
    pub documented_conflicts: Vec<Violation>,
}

impl ValidationReport {
    /// `true` when no new (undocumented) violation was found.
    pub fn is_ok(&self) -> bool {
        self.violations.is_empty()
    }
}

/// Validate a raw claim slice, returning **all** violations in table order:
/// every duplicate-GPIO pair, then every output-kind misuse.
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

/// Validate a table, leaving only genuinely new violations in
/// [`ValidationReport::violations`].
pub fn validate_table(table: &BoardTable) -> ValidationReport {
    let (documented_conflicts, violations) =
        validate_claims(table.claims)
            .into_iter()
            .partition(|violation| {
                table
                    .known_conflicts
                    .iter()
                    .any(|known| known.matches(violation))
            });
    ValidationReport {
        variant: table.variant,
        violations,
        documented_conflicts,
    }
}

/// A compile-time pin table plus the hardware conflicts it deliberately
/// documents.
#[derive(Clone, Copy, Debug)]
pub struct BoardTable {
    pub board: BoardId,
    pub variant: BoardVariant,
    pub claims: &'static [Claim],
    pub known_conflicts: &'static [KnownConflict],
}

impl BoardTable {
    /// Validate this table; see [`validate_table`].
    pub fn validate(&self) -> ValidationReport {
        validate_table(self)
    }

    /// Readable multi-line table dump, including documented conflicts.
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
            "{} [{}] — {} claim(s)",
            self.board,
            self.variant,
            self.claims.len()
        )?;
        writeln!(f, "{:<5} {:<20} Kind", "GPIO", "Role")?;
        writeln!(f, "{:<5} {:<20} ----", "----", "----")?;
        for claim in self.claims {
            writeln!(f, "{:<5} {:<20} {}", claim.gpio, claim.role, claim.kind)?;
        }
        if !self.known_conflicts.is_empty() {
            writeln!(f, "Known hardware conflicts:")?;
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

/// All same-GPIO role pairs between two claim tables, sorted by GPIO.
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

/// Front-end module fitted to the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FemKind {
    /// No FEM PA path (or the path is not populated/fitted).
    None,
    /// GC1109. Its PA path adds 11 dB, so the radio's 22 dBm ceiling becomes
    /// an 11 dBm input ceiling.
    Gc1109,
    /// KCT8103L. Its PA path adds 13 dB, so the radio's 22 dBm ceiling becomes
    /// a 9 dBm input ceiling.
    Kct8103L,
}

impl FemKind {
    /// Board-side PA gain in dB. `None` is the no-PA-path/bypass case.
    pub const fn gain_db(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Gc1109 => 11,
            Self::Kct8103L => 13,
        }
    }

    /// Maximum safe radio output when the PA path is enabled, or `None` when
    /// there is no PA path to protect.
    pub const fn pa_clamp_dbm(self) -> Option<u8> {
        match self {
            Self::None => None,
            Self::Gc1109 | Self::Kct8103L => Some(RADIO_MAX_DBM - self.gain_db()),
        }
    }

    /// `true` when this kind has an external PA path that must be clamped.
    pub const fn has_pa_path(self) -> bool {
        self.pa_clamp_dbm().is_some()
    }
}

/// Non-pin facts for one board id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardProfile {
    pub board: BoardId,
    pub flash_mb: u8,
    pub psram: Option<PsramProfile>,
    pub fem: FemKind,
}

impl BoardProfile {
    /// `true` when this board has a FEM PA path.
    pub const fn has_fem_pa_path(self) -> bool {
        self.fem.has_pa_path()
    }

    /// Validate a requested radio power against this board's FEM mode.
    pub const fn checked_radio_dbm(self, requested: u8) -> Result<u8, RadioClampError> {
        checked_radio_dbm(requested, self.fem)
    }
}

/// Requested radio power exceeds a board's safe PA-path input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioClampError {
    /// Requested power is above the SX1262's own 22 dBm ceiling.
    AboveRadioMax { requested: u8 },
    /// Requested power is above the FEM PA path's safe input clamp.
    ExceedsFemClamp {
        requested: u8,
        clamp_dbm: u8,
        fem_mode: FemKind,
    },
}

impl fmt::Display for RadioClampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AboveRadioMax { requested } => write!(
                f,
                "requested {requested} dBm exceeds the radio's {RADIO_MAX_DBM} dBm ceiling"
            ),
            Self::ExceedsFemClamp {
                requested,
                clamp_dbm,
                fem_mode,
            } => write!(
                f,
                "requested {requested} dBm exceeds the {clamp_dbm} dBm {fem_mode:?} FEM PA-path clamp; \
                 driving 22 dBm into the PA path is the documented way to destroy the front end"
            ),
        }
    }
}

impl std::error::Error for RadioClampError {}

/// Validate a requested radio power against a FEM mode.
///
/// `FemKind::None` means there is no FEM PA path, or it is deliberately
/// bypassed, so the radio's own [`RADIO_MAX_DBM`] ceiling applies. When a PA
/// path is enabled, `requested` must be at or below `22 - gain`:
/// 11 dBm for GC1109 and 9 dBm for KCT8103L. **Driving 22 dBm into either PA
/// path is the documented way to destroy the front end**, so this function
/// returns an error instead of silently overdriving or clamping.
pub const fn checked_radio_dbm(requested: u8, fem_mode: FemKind) -> Result<u8, RadioClampError> {
    if requested > RADIO_MAX_DBM {
        return Err(RadioClampError::AboveRadioMax { requested });
    }
    if let Some(clamp_dbm) = fem_mode.pa_clamp_dbm() {
        if requested > clamp_dbm {
            return Err(RadioClampError::ExceedsFemClamp {
                requested,
                clamp_dbm,
                fem_mode,
            });
        }
    }
    Ok(requested)
}

// ── Board profiles ───────────────────────────────────────────────────────────

pub const T_DECK_PLUS_PROFILE: BoardProfile = BoardProfile {
    board: BoardId::TDeckPlus,
    flash_mb: 16,
    psram: Some(PsramProfile {
        size_mb: 8,
        mode: PsramMode::Octal,
    }),
    fem: FemKind::None,
};

/// R2 is mapped to the GC1109 / V4.2 FEM split and R8 to KCT8103L / V4.3.
/// That mapping is the one assumption the supplied pin review does not spell
/// out unambiguously; the two board ids are the only Heltec revisions in this
/// table, and the FEM split has to attach to one of them.
pub const HELTEC_V4_R2_PROFILE: BoardProfile = BoardProfile {
    board: BoardId::HeltecV4R2,
    flash_mb: 16,
    psram: Some(PsramProfile {
        size_mb: 2,
        mode: PsramMode::Quad,
    }),
    fem: FemKind::Gc1109,
};

pub const HELTEC_V4_R8_PROFILE: BoardProfile = BoardProfile {
    board: BoardId::HeltecV4R8,
    flash_mb: 16,
    psram: Some(PsramProfile {
        size_mb: 8,
        mode: PsramMode::Octal,
    }),
    fem: FemKind::Kct8103L,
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
    known_conflicts: T_DECK_PLUS_KNOWN_CONFLICTS,
};

// ── Heltec V4 R2 (GC1109, 2 MB quad PSRAM) ───────────────────────────────────

/// Heltec V4 R2 (GC1109) Bare claims. The Bare and TftKit tables spell the
/// common rows out separately because stable Rust cannot concatenate const
/// slices in an array literal.
///
/// FEM split: this GC1109 revision controls CPS from GPIO46 (also an S3 boot
/// strap) while SX1262 DIO2 drives CTX, so GPIO5 is board-reserved.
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
    Claim {
        gpio: 46,
        role: Role::FemCps,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 5,
        role: Role::BoardReserved(5),
        kind: Kind::Reserved,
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

/// Heltec V4 R2 (GC1109) TftKit claims. The GPIO17/18/21 LCD rows here
/// collide with the Bare variant's OLED rows; the two tables are never
/// combined, and the cross-variant test makes that selection explicit.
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
    Claim {
        gpio: 46,
        role: Role::FemCps,
        kind: Kind::StrapInput,
    },
    Claim {
        gpio: 5,
        role: Role::BoardReserved(5),
        kind: Kind::Reserved,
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

pub const HELTEC_V4_R2_BARE_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4R2,
    variant: BoardVariant::HeltecV4R2Bare,
    claims: HELTEC_V4_R2_BARE_CLAIMS,
    known_conflicts: &[],
};

pub const HELTEC_V4_R2_TFT_KIT_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4R2,
    variant: BoardVariant::HeltecV4R2TftKit,
    claims: HELTEC_V4_R2_TFT_KIT_CLAIMS,
    known_conflicts: &[],
};

// ── Heltec V4 R8 (KCT8103L, 8 MB octal PSRAM) ────────────────────────────────

/// Heltec V4 R8 (KCT8103L) Bare claims.
///
/// GPIO33-37 are `Reserved` for octal PSRAM. The R2 roles they displace are
/// LcdMosi (33), GnssEn (34), ButtonAux (35), VextEn (36), and AdcCtrl (37);
/// those roles are intentionally absent from this table because the conflict
/// is electrical, not a preference.
const HELTEC_V4_R8_BARE_CLAIMS: &[Claim] = &[
    // base claims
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
        gpio: 5,
        role: Role::FemCtx,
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
        gpio: 0,
        role: Role::ButtonUser,
        kind: Kind::StrapInput,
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

/// Heltec V4 R8 (KCT8103L) TftKit claims.
///
/// `LcdMosi` is deliberately absent: GPIO33 is reserved for octal PSRAM on
/// this board id. See [`HELTEC_V4_R8_BARE_CLAIMS`] for the full 33-37
/// reservation table.
const HELTEC_V4_R8_TFT_KIT_CLAIMS: &[Claim] = &[
    // base claims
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
        gpio: 5,
        role: Role::FemCtx,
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
        gpio: 0,
        role: Role::ButtonUser,
        kind: Kind::StrapInput,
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
    // TFT kit display + touch (no LcdMosi: GPIO33 is PSRAM-reserved)
    Claim {
        gpio: 17,
        role: Role::LcdSck,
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

pub const HELTEC_V4_R8_BARE_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4R8,
    variant: BoardVariant::HeltecV4R8Bare,
    claims: HELTEC_V4_R8_BARE_CLAIMS,
    known_conflicts: &[],
};

pub const HELTEC_V4_R8_TFT_KIT_TABLE: BoardTable = BoardTable {
    board: BoardId::HeltecV4R8,
    variant: BoardVariant::HeltecV4R8TftKit,
    claims: HELTEC_V4_R8_TFT_KIT_CLAIMS,
    known_conflicts: &[],
};

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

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
    fn every_table_validates_with_zero_new_violations() {
        for &variant in ALL_BOARD_VARIANTS {
            let report = variant.validate();
            assert!(
                report.is_ok(),
                "{} has violations:\n{}\n\n{}",
                variant,
                report
                    .violations
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
                variant.table()
            );
        }
    }

    #[test]
    fn table_row_counts_are_pinned() {
        assert_eq!(BoardVariant::TDeckPlus.claims().len(), 27);
        assert_eq!(BoardVariant::HeltecV4R2Bare.claims().len(), 30);
        assert_eq!(BoardVariant::HeltecV4R2TftKit.claims().len(), 37);
        assert_eq!(BoardVariant::HeltecV4R8Bare.claims().len(), 30);
        assert_eq!(BoardVariant::HeltecV4R8TftKit.claims().len(), 36);
    }

    #[test]
    fn every_role_in_every_table_is_retrievable_by_lookup() {
        for &variant in ALL_BOARD_VARIANTS {
            let claims = variant.claims();
            for claim in claims {
                assert_eq!(
                    role_gpio(claims, claim.role),
                    Some(claim.gpio),
                    "{}: role {} should resolve to GPIO{}",
                    variant,
                    claim.role,
                    claim.gpio
                );
                assert_eq!(
                    variant.gpio_for(claim.role),
                    Some(claim.gpio),
                    "{}: BoardVariant::gpio_for({}) mismatch",
                    variant,
                    claim.role
                );
            }
        }
    }

    #[test]
    fn t_deck_gpio16_conflict_is_visible_and_documented() {
        let variant = BoardVariant::TDeckPlus;
        assert_eq!(variant.gpio_for(Role::LcdRst), Some(16));
        assert_eq!(variant.gpio_for(Role::TouchInt), Some(16));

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
        assert!(report.violations.is_empty());
        assert_eq!(report.documented_conflicts.len(), 1);
        assert!(T_DECK_PLUS_KNOWN_CONFLICTS[0].matches(&report.documented_conflicts[0]));

        assert_eq!(
            find_duplicate_gpio(variant.claims()),
            Some((16, Role::LcdRst, Role::TouchInt))
        );
    }

    #[test]
    fn heltec_bare_and_kit_collide_on_17_18_21_only_across_variants() {
        for (bare, kit) in [
            (BoardVariant::HeltecV4R2Bare, BoardVariant::HeltecV4R2TftKit),
            (BoardVariant::HeltecV4R8Bare, BoardVariant::HeltecV4R8TftKit),
        ] {
            // Neither variant is internally invalid: the collision exists
            // only because the operator selected one display kit or the other.
            assert!(bare.validate().is_ok(), "{bare} should be internally valid");
            assert!(kit.validate().is_ok(), "{kit} should be internally valid");

            let collisions = cross_table_collisions(bare.claims(), kit.claims());
            let summary: Vec<(u8, Role, Role)> = collisions
                .iter()
                // Shared common rows are expected to keep the same role on
                // both variants; only role-changing pins are the collision
                // caused by choosing one display kit over the other.
                .filter(|collision| collision.left != collision.right)
                .map(|collision| (collision.gpio, collision.left, collision.right))
                .collect();
            assert_eq!(
                summary,
                vec![
                    (17, Role::OledSda, Role::LcdSck),
                    (18, Role::OledScl, Role::LcdRst),
                    (21, Role::OledRst, Role::LcdBacklight),
                ],
                "{bare} vs {kit}"
            );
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
    fn r8_octal_psram_pins_are_reserved_and_displace_their_r2_roles() {
        for &variant in &[BoardVariant::HeltecV4R8Bare, BoardVariant::HeltecV4R8TftKit] {
            for gpio in 33..=37 {
                assert_single_claim(
                    variant.claims(),
                    gpio,
                    Role::BoardReserved(gpio),
                    Kind::Reserved,
                );
            }
            assert_eq!(variant.gpio_for(Role::LcdMosi), None);
            assert_eq!(variant.gpio_for(Role::GnssEn), None);
            assert_eq!(variant.gpio_for(Role::ButtonAux), None);
            assert_eq!(variant.gpio_for(Role::VextEn), None);
            assert_eq!(variant.gpio_for(Role::AdcCtrl), None);
        }

        let r2_kit = BoardVariant::HeltecV4R2TftKit;
        assert_eq!(r2_kit.gpio_for(Role::LcdMosi), Some(33));
        assert_eq!(r2_kit.gpio_for(Role::GnssEn), Some(34));
        assert_eq!(r2_kit.gpio_for(Role::ButtonAux), Some(35));
        assert_eq!(r2_kit.gpio_for(Role::VextEn), Some(36));
        assert_eq!(r2_kit.gpio_for(Role::AdcCtrl), Some(37));
    }

    #[test]
    fn fem_split_is_encoded_per_heltec_revision() {
        let r2 = BoardVariant::HeltecV4R2TftKit;
        assert_eq!(r2.gpio_for(Role::FemCps), Some(46));
        assert_eq!(r2.gpio_for(Role::FemCtx), None);
        assert_eq!(r2.gpio_for(Role::BoardReserved(5)), Some(5));

        let r8 = BoardVariant::HeltecV4R8TftKit;
        assert_eq!(r8.gpio_for(Role::FemCtx), Some(5));
        assert_eq!(r8.gpio_for(Role::FemCps), None);
    }

    #[test]
    fn board_profiles_match_the_supplied_memory_and_fem_facts() {
        assert_eq!(
            BoardId::TDeckPlus.profile().psram,
            Some(PsramProfile {
                size_mb: 8,
                mode: PsramMode::Octal,
            })
        );
        assert_eq!(BoardId::TDeckPlus.profile().fem, FemKind::None);
        assert_eq!(BoardId::TDeckPlus.profile().flash_mb, 16);

        assert_eq!(
            BoardId::HeltecV4R2.profile().psram,
            Some(PsramProfile {
                size_mb: 2,
                mode: PsramMode::Quad,
            })
        );
        assert_eq!(BoardId::HeltecV4R2.profile().fem, FemKind::Gc1109);
        assert!(BoardId::HeltecV4R2.profile().has_fem_pa_path());
        assert_eq!(BoardId::HeltecV4R2.profile().flash_mb, 16);

        assert_eq!(
            BoardId::HeltecV4R8.profile().psram,
            Some(PsramProfile {
                size_mb: 8,
                mode: PsramMode::Octal,
            })
        );
        assert_eq!(BoardId::HeltecV4R8.profile().fem, FemKind::Kct8103L);
        assert!(BoardId::HeltecV4R8.profile().has_fem_pa_path());
        assert_eq!(BoardId::HeltecV4R8.profile().flash_mb, 16);

        for &board in ALL_BOARD_IDS {
            assert_eq!(board.profile().board, board);
            for &variant in board.variants() {
                assert_eq!(variant.board_id(), board);
                assert_eq!(variant.profile(), board.profile());
            }
        }
    }

    #[test]
    fn checked_radio_dbm_accepts_bypass_and_clamps_each_fem_path() {
        // No FEM / bypass: the radio may use its own full 22 dBm ceiling.
        assert_eq!(checked_radio_dbm(22, FemKind::None), Ok(22));
        assert_eq!(checked_radio_dbm(0, FemKind::None), Ok(0));
        assert_eq!(
            checked_radio_dbm(23, FemKind::None),
            Err(RadioClampError::AboveRadioMax { requested: 23 })
        );

        // GC1109 PA path: 22 - 11 = 11 dBm input ceiling.
        assert_eq!(checked_radio_dbm(11, FemKind::Gc1109), Ok(11));
        assert_eq!(FemKind::Gc1109.pa_clamp_dbm(), Some(11));
        assert_eq!(FemKind::Gc1109.gain_db(), 11);
        assert_eq!(
            checked_radio_dbm(12, FemKind::Gc1109),
            Err(RadioClampError::ExceedsFemClamp {
                requested: 12,
                clamp_dbm: 11,
                fem_mode: FemKind::Gc1109,
            })
        );
        assert!(checked_radio_dbm(22, FemKind::Gc1109).is_err());

        // KCT8103L PA path: 22 - 13 = 9 dBm input ceiling.
        assert_eq!(checked_radio_dbm(9, FemKind::Kct8103L), Ok(9));
        assert_eq!(FemKind::Kct8103L.pa_clamp_dbm(), Some(9));
        assert_eq!(FemKind::Kct8103L.gain_db(), 13);
        assert!(checked_radio_dbm(10, FemKind::Kct8103L).is_err());
        assert!(checked_radio_dbm(22, FemKind::Kct8103L).is_err());

        // Board profiles feed the same rule directly.
        assert_eq!(BoardId::TDeckPlus.profile().checked_radio_dbm(22), Ok(22));
        assert_eq!(BoardId::HeltecV4R2.profile().checked_radio_dbm(11), Ok(11));
        assert!(BoardId::HeltecV4R2.profile().checked_radio_dbm(22).is_err());
        assert_eq!(BoardId::HeltecV4R8.profile().checked_radio_dbm(9), Ok(9));
    }

    #[test]
    fn table_printer_includes_every_claim_and_conflict() {
        let text = format_table(BoardVariant::TDeckPlus.table());
        assert!(text.contains("T-Deck Plus"));
        assert!(text.contains("GPIO"));
        for claim in BoardVariant::TDeckPlus.claims() {
            assert!(
                text.contains(&claim.role.to_string()),
                "printer omitted role {}:\n{text}",
                claim.role
            );
        }
        assert!(text.contains("Known hardware conflicts"));
        assert!(text.contains("GT911"));
    }
}
