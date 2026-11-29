// SPDX-License-Identifier: GPL-3.0-only
//! `heltec-probe` output formatting and verdicts — pure Rust, host-tested.
//!
//! The `heltec-probe` firmware build (`firmware/Cargo.toml`) answers three
//! unknowns about a Heltec WiFi LoRa 32 V4 + touch kit that cannot be seen
//! with the case closed: the FEM part (GC1109 vs KCT8103L), the memory part
//! (2 MB quad R2 vs 8 MB octal R8) and whether the TFT/touch kit is fitted.
//! The hardware half lives in `firmware/src/heltec_probe.rs`; everything that
//! can be decided or rendered without touching a register lives here so it
//! runs under `cargo test --workspace` (the detached `firmware` workspace's
//! own tests never execute — see this crate's `lib.rs` doc).
//!
//! # Output contract
//!
//! Every line the probe prints starts with [`LINE_PREFIX`] (`probe: `), has no
//! timestamp and no ESP-IDF logger prefix, and states one fact. The owner
//! pastes the serial log, so the block must be readable and greppable:
//!
//! ```text
//! probe: begin build=heltec-probe version="abc1234" target_board="Heltec V4 R2 TftKit" format=1
//! probe: expect flash=16MB psram=2-mb-quad fem_gpio2=LOW:GC1109,HIGH:KCT8103L
//! probe: chip model=ESP32-S3 revision=v0.2 cores=2 flash_mb=16 mac=AA:BB:CC:DD:EE:FF
//! probe: psram build_mode=quad
//! probe: psram initialized=yes size_mb=2 spiram_heap_mb=2 expected=2-mb-quad verdict=MATCHES_CONFIGURED conclusive=yes
//! probe: psram note="2 MB quad PSRAM initialised and usable: this is the R2 memory part (ESP32-S3R2)"
//! probe: fem ldo=on csd=low raw=LOW pull_down=LOW pull_up=LOW agree=yes verdict=GC1109 kind=GC1109 confidence=high
//! probe: i2c bus=touch sda=47 scl=48 acked=0x2E count=1
//! probe: panel gate=run reason="CHSC6x 0x2E ACKed on 47/48 and no SSD1306 on 17/18 (touch kit confirmed)"
//! probe: panel wire spi3 sck=17 mosi=33 cs=15 dc=16 rst=18 bl=21 model=ST7789 size=240x320 rotation=Deg90 wires=3 no_miso=yes inversion=Normal color_order=Rgb
//! probe: done stages_failed=0 reset=needed
//! ```
//!
//! Every formatter returns a string whose lines each start with
//! [`LINE_PREFIX`] and which ends with exactly one `\n`; the tests pin that.
//!
//! # Conclusions are limited to what this build can prove
//!
//! The probe runs under a *compiled* sdkconfig, and some observations only
//! identify the fitted part when that sdkconfig matches the part's bus mode.
//! `target_board=` names the wiring this build drives (a build target, never a
//! detection result), and [`format_psram`] prints `conclusive=yes|no`: a 0 MB
//! PSRAM reading is only evidence about the memory part when the quad overlay
//! was compiled in (`scripts/build-heltec-probe.sh`). Without that overlay the
//! note says the result is inconclusive rather than naming a part — see
//! [`PsramBuildMode`].
//!
//! # FEM verdict
//!
//! GPIO2 (CSD) is driven LOW before the FEM LDO comes up, then read three
//! times: floating, with an internal pull-down, and with an internal pull-up.
//! A line that is actually driven by the FEM reads the same all three times;
//! a floating line reads LOW under the pull-down and HIGH under the pull-up.
//! [`fem_verdict`] therefore only returns a part when all three reads agree,
//! and `Unknown` (never a PA-enabled state) when they do not.

use crate::board::{BoardVariant, FemKind, MemoryVariant, PanelColorOrder, PanelInversion};

/// Prefix every probe line starts with. One constant so the whole block is
/// extractable with `grep '^probe: '`.
pub const LINE_PREFIX: &str = "probe: ";

/// Version of the block shape below. Bump only when a consumer must not diff
/// old and new captures as the same schema.
pub const FORMAT_VERSION: u8 = 1;

/// CHSC6x touch controller I2C address (expected on GPIO47/48 on the kit).
pub const CHSC6X_ADDR: u8 = 0x2E;

/// SSD1306 128x64 OLED I2C addresses. Either one on GPIO17/18 means the bare
/// board, not the TFT/touch kit.
pub const SSD1306_ADDRS: [u8; 2] = [0x3C, 0x3D];

fn push_line(out: &mut String, line: &str) {
    out.push_str(LINE_PREFIX);
    out.push_str(line);
    out.push('\n');
}

/// `LOW` / `HIGH` for a raw pin level (true = HIGH).
pub const fn level_str(high: bool) -> &'static str {
    if high {
        "HIGH"
    } else {
        "LOW"
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Strip characters that would break the one-line-per-fact contract out of a
/// runtime error string (ESP-IDF errors can contain them in principle).
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect()
}

// ── Chip ─────────────────────────────────────────────────────────────────────

/// Raw facts read from `esp_chip_info()` + the flash driver + eFuse MAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChipFacts {
    /// `esp_chip_model_t` value (ESP32-S3 is 9).
    pub model: u32,
    /// `esp_chip_info_t::revision`, in IDF's `MXX` encoding (2 = v0.2).
    pub revision: u16,
    pub cores: u8,
    /// Flash size in bytes, or 0 when the driver could not report it.
    pub flash_bytes: u32,
    /// Base MAC, factory-programmed.
    pub mac: [u8; 6],
}

/// `esp_chip_model_t` → the name a human recognises.
pub const fn chip_model_name(model: u32) -> &'static str {
    match model {
        1 => "ESP32",
        2 => "ESP32-S2",
        9 => "ESP32-S3",
        5 => "ESP32-C3",
        12 => "ESP32-C2",
        13 => "ESP32-C6",
        16 => "ESP32-H2",
        18 => "ESP32-P4",
        999 => "POSIX-Linux",
        _ => "UNRECOGNISED",
    }
}

/// IDF's `revision` encoding (`major * 100 + minor`) → `v0.2` / `v1.0`.
pub fn revision_str(revision: u16) -> String {
    format!("v{}.{}", revision / 100, revision % 100)
}

/// One `probe: chip ...` line.
pub fn format_chip(facts: &ChipFacts) -> String {
    let mut out = String::new();
    let mac = format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        facts.mac[0], facts.mac[1], facts.mac[2], facts.mac[3], facts.mac[4], facts.mac[5]
    );
    let flash = if facts.flash_bytes == 0 {
        "unknown".to_string()
    } else {
        format!("{}", facts.flash_bytes / (1024 * 1024))
    };
    push_line(
        &mut out,
        &format!(
            "chip model={} revision={} cores={} flash_mb={} mac={}",
            chip_model_name(facts.model),
            revision_str(facts.revision),
            facts.cores,
            flash,
            mac
        ),
    );
    out
}

// ── Header ──────────────────────────────────────────────────────────────────

/// The `probe: begin` / `probe: expect` / `probe: safety` preamble.
///
/// `version` is `MESHCADET_BUILD_VERSION` (the firmware git short SHA, with a
/// `-dirty` suffix for uncommitted trees — see `firmware/build.rs`).
pub fn format_header(version: &str, variant: BoardVariant) -> String {
    let profile = variant.profile();
    let psram = match profile.psram {
        Some(psram) => format!("{}-mb-{}", psram.size_mb, psram_mode_str(psram.mode)),
        None => "none".to_string(),
    };
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "begin build=heltec-probe version=\"{}\" target_board=\"{}\" format={}",
            one_line(version),
            variant,
            FORMAT_VERSION
        ),
    );
    push_line(
        &mut out,
        &format!(
            "expect flash={}MB psram={} fem_gpio2=LOW:GC1109,HIGH:KCT8103L",
            profile.flash_mb, psram
        ),
    );
    push_line(
        &mut out,
        "safety radio=never_initialised tx=impossible gpio5=untouched pa=disabled",
    );
    out
}

fn psram_mode_str(mode: crate::board::PsramMode) -> &'static str {
    match mode {
        crate::board::PsramMode::Quad => "quad",
        crate::board::PsramMode::Octal => "octal",
    }
}

/// Which PSRAM bus mode the probe binary was actually compiled with.
///
/// This is the build assumption every PSRAM conclusion depends on, so it is a
/// first-class value rather than a string compare spread over the formatter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PsramBuildMode {
    /// The quad overlay was applied
    /// (`MESHCADET_HELTEC_PROBE_PSRAM_MODE=quad`, which
    /// `firmware/scripts/build-heltec-probe.sh` sets together with
    /// `sdkconfig.heltec-probe.defaults`). This is the mode the targeted 2 MB
    /// quad part needs.
    Quad,
    /// The repo's default octal `sdkconfig.defaults` is in effect: either the
    /// witness value was never set (a plain `--features heltec-probe` build) or
    /// it says `octal`. A quad part cannot initialise under this mode.
    Octal,
    /// A witness value this module does not recognise. Treated exactly like
    /// [`Self::Octal`]: not the mode the targeted part needs.
    Unrecognised,
}

impl PsramBuildMode {
    /// Classify the `option_env!("MESHCADET_HELTEC_PROBE_PSRAM_MODE")` witness.
    ///
    /// `None` means the build did not go through
    /// `scripts/build-heltec-probe.sh`, which in this repo means the octal
    /// `sdkconfig.defaults` is compiled in — not "unknown mode".
    pub fn from_witness(witness: Option<&str>) -> Self {
        match witness.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("quad") => Self::Quad,
            None => Self::Octal,
            Some(value) if value.eq_ignore_ascii_case("octal") => Self::Octal,
            Some(_) => Self::Unrecognised,
        }
    }

    /// `true` only for the overlay build this probe is designed around.
    pub const fn is_quad(self) -> bool {
        matches!(self, Self::Quad)
    }

    /// `true` when this build compiled the bus mode `configured` needs, so a
    /// PSRAM init failure is itself evidence about the fitted part.
    ///
    /// Only the `quad` witness counts as a match, and only for the R2 part this
    /// probe is defined around. No probe build configures the octal part today,
    /// and an absent witness means "the repo's octal default", not "an octal
    /// build for an octal part" — so an R8-configured caller is answered
    /// conservatively (`false`) rather than inheriting a match that was never
    /// witnessed.
    pub const fn matches_configured(self, configured: MemoryVariant) -> bool {
        match configured {
            MemoryVariant::R2 => self.is_quad(),
            MemoryVariant::R8 => false,
        }
    }
}

/// A line naming the build's configured PSRAM mode, plus a warning whenever the
/// compiled mode is not the quad mode this probe targets.
///
/// `witness` is the raw `option_env!("MESHCADET_HELTEC_PROBE_PSRAM_MODE")`
/// value (see [`PsramBuildMode::from_witness`]). The warning fires for an
/// unset witness (plain `cargo build --features heltec-probe`, which compiles
/// the repo's octal `sdkconfig.defaults`), an explicit `octal`, and any
/// unrecognised value — never only for the unset case, because an explicitly
/// non-quad build is just as unable to answer the memory-part question.
pub fn format_psram_build_mode(witness: Option<&str>) -> String {
    let mode = PsramBuildMode::from_witness(witness);
    let mut out = String::new();
    match witness {
        Some(value) => push_line(&mut out, &format!("psram build_mode={}", one_line(value))),
        None => push_line(&mut out, "psram build_mode=unset"),
    }
    if !mode.is_quad() {
        push_line(
            &mut out,
            "psram WARNING build_mode is not the quad mode this probe targets (the repo \
             default sdkconfig is octal): a 0 MB reading is then NOT evidence about the \
             fitted memory part, because the targeted part cannot initialise under this \
             mode either — such a reading is marked conclusive=no. Rebuild via \
             scripts/build-heltec-probe.sh before drawing any conclusion about the memory \
             part",
        );
    }
    out
}

// ── PSRAM ───────────────────────────────────────────────────────────────────

/// What the PSRAM observation means for the memory-part question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PsramVerdict {
    /// PSRAM initialised at exactly the configured part's size.
    MatchesConfigured,
    /// PSRAM did not initialise (or reported 0 bytes).
    NotInitialised,
    /// PSRAM initialised but at a different size than the configured part.
    SizeMismatch,
}

impl PsramVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MatchesConfigured => "MATCHES_CONFIGURED",
            Self::NotInitialised => "NOT_INITIALISED",
            Self::SizeMismatch => "SIZE_MISMATCH",
        }
    }

    /// `true` when this observation identifies the fitted part *given* whether
    /// the build compiled the bus mode that part needs.
    ///
    /// An initialised PSRAM is informative on its own (it initialises only at
    /// the size and bus mode it really is), so `MATCHES_CONFIGURED` and
    /// `SIZE_MISMATCH` are conclusive either way. `NOT_INITIALISED` is only
    /// evidence when the compiled mode matches the configured part — under the
    /// wrong mode the *correct* part also fails to initialise, so `0 MB` proves
    /// nothing. This is the rule that keeps the zero-MB note from inverting the
    /// answer in a default (octal) build.
    pub const fn is_conclusive(self, mode_matches_configured: bool) -> bool {
        match self {
            Self::MatchesConfigured | Self::SizeMismatch => true,
            Self::NotInitialised => mode_matches_configured,
        }
    }
}

/// Classify a PSRAM observation against the memory part this build targets.
///
/// `size_bytes` is `esp_psram_get_size()`, which is 0 when PSRAM did not
/// initialise. `configured` is the `MemoryVariant` the build was compiled for
/// (R2 — quad — for the probe).
pub fn psram_verdict(
    configured: MemoryVariant,
    initialized: bool,
    size_bytes: usize,
) -> PsramVerdict {
    let expected = configured
        .profile()
        .psram
        .map(|psram| psram.size_mb as usize * 1024 * 1024)
        .unwrap_or(0);
    if !initialized || size_bytes == 0 {
        return PsramVerdict::NotInitialised;
    }
    if size_bytes == expected {
        PsramVerdict::MatchesConfigured
    } else {
        PsramVerdict::SizeMismatch
    }
}

/// The `probe: psram ...` fact line plus its implication note (and, when the
/// compiled mode is not quad, the warning above).
///
/// `size_bytes` / `heap_bytes` are `esp_psram_get_size()` and
/// `heap_caps_get_total_size(MALLOC_CAP_SPIRAM)`.
///
/// # Conclusion strength depends on the build
///
/// `build_mode` is the build-time witness, not a hardware fact. A `0 MB`
/// reading only rules the targeted part *out* when the compiled PSRAM bus mode
/// is the one that part needs ([`PsramBuildMode::matches_configured`]); in a
/// default (octal) build the correct 2 MB quad part also reports `0 MB`, so the
/// note there says "inconclusive" and never names a part. `conclusive=` on the
/// fact line carries the same judgement in one greppable token.
pub fn format_psram(
    configured: MemoryVariant,
    build_mode: Option<&str>,
    initialized: bool,
    size_bytes: usize,
    heap_bytes: usize,
) -> String {
    let mut out = format_psram_build_mode(build_mode);
    let mode = PsramBuildMode::from_witness(build_mode);
    let verdict = psram_verdict(configured, initialized, size_bytes);
    let conclusive = verdict.is_conclusive(mode.matches_configured(configured));
    let size_mb = size_bytes / (1024 * 1024);
    let heap_mb = heap_bytes / (1024 * 1024);
    let expected = match configured.profile().psram {
        Some(psram) => format!("{}-mb-{}", psram.size_mb, psram_mode_str(psram.mode)),
        None => "none".to_string(),
    };
    push_line(
        &mut out,
        &format!(
            "psram initialized={} size_mb={} spiram_heap_mb={} expected={} verdict={} \
             conclusive={}",
            yes_no(initialized),
            size_mb,
            heap_mb,
            expected,
            verdict.as_str(),
            yes_no(conclusive)
        ),
    );
    let note = match verdict {
        PsramVerdict::MatchesConfigured => format!(
            "{size_mb} MB {mode} PSRAM initialised and usable: this is the \
             {memory} memory part (ESP32-S3{memory})",
            mode = mode_word(configured),
            memory = memory_word(configured),
        ),
        PsramVerdict::NotInitialised if conclusive => "0 MB means PSRAM did NOT initialise, \
             and this build compiled the QUAD mode an R2 needs (build_mode=quad): the fitted \
             part is therefore not a 2 MB quad R2 — almost certainly the 8 MB OCTAL \
             ESP32-S3R8 (R8, needs CONFIG_SPIRAM_MODE_OCT) — or PSRAM is disabled in \
             sdkconfig. An R2 never reports 0 MB in a quad build"
            .to_string(),
        PsramVerdict::NotInitialised => "0 MB means PSRAM did NOT initialise, but this build \
             did NOT use the quad overlay (build_mode is not quad), so the compiled PSRAM bus \
             mode is not the one the targeted part needs and the correct part fails to \
             initialise here too. This result is INCONCLUSIVE: it says nothing about which \
             memory part is fitted. Rebuild via scripts/build-heltec-probe.sh (it applies \
             sdkconfig.heltec-probe.defaults with CONFIG_SPIRAM_MODE_QUAD=y) and re-run \
             before drawing any conclusion"
            .to_string(),
        PsramVerdict::SizeMismatch => format!(
            "PSRAM initialised at {size_mb} MB but this build targets a {expected} part: \
             the memory part is not the one this probe was built for (an initialised PSRAM \
             means the compiled bus mode matches the fitted part)"
        ),
    };
    push_line(&mut out, &format!("psram note=\"{}\"", note));
    out
}

const fn mode_word(configured: MemoryVariant) -> &'static str {
    match configured {
        MemoryVariant::R2 => "quad",
        MemoryVariant::R8 => "octal",
    }
}

const fn memory_word(configured: MemoryVariant) -> &'static str {
    match configured {
        MemoryVariant::R2 => "R2",
        MemoryVariant::R8 => "R8",
    }
}

// ── FEM ─────────────────────────────────────────────────────────────────────

/// Runtime FEM verdict from the GPIO2 identify sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FemVerdict {
    /// GPIO2 reads LOW: GC1109 (Heltec V4.2).
    Gc1109,
    /// GPIO2 reads HIGH: KCT8103L (Heltec V4.3).
    Kct8103L,
    /// Reads disagree (floating) or are otherwise not unanimous.
    Unknown,
}

impl FemVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gc1109 => "GC1109",
            Self::Kct8103L => "KCT8103L",
            Self::Unknown => "UNKNOWN",
        }
    }

    /// The board table's runtime kind. `Unknown` is the PA-forbidden state.
    pub const fn fem_kind(self) -> FemKind {
        match self {
            Self::Gc1109 => FemKind::Gc1109,
            Self::Kct8103L => FemKind::Kct8103L,
            Self::Unknown => FemKind::Unknown,
        }
    }

    pub const fn confidence(self) -> &'static str {
        match self {
            Self::Unknown => "none",
            Self::Gc1109 | Self::Kct8103L => "high",
        }
    }
}

/// Decide the FEM part from three GPIO2 reads.
///
/// `raw_high` is the read with no internal pull, `pull_down_high` with the
/// internal pull-down applied and `pull_up_high` with the internal pull-up.
/// All three must agree: a floating line is pulled LOW by the pull-down and
/// HIGH by the pull-up, so a disagreement means the pin is not being driven
/// and the part cannot be named. HIGH = KCT8103L, LOW = GC1109.
pub const fn fem_verdict(raw_high: bool, pull_down_high: bool, pull_up_high: bool) -> FemVerdict {
    if pull_down_high != pull_up_high {
        return FemVerdict::Unknown;
    }
    if raw_high != pull_down_high {
        return FemVerdict::Unknown;
    }
    if raw_high {
        FemVerdict::Kct8103L
    } else {
        FemVerdict::Gc1109
    }
}

/// The one-line `probe: fem ...` fact: level, both pull-reads, verdict.
pub fn format_fem(raw_high: bool, pull_down_high: bool, pull_up_high: bool) -> String {
    let verdict = fem_verdict(raw_high, pull_down_high, pull_up_high);
    let agree = pull_down_high == pull_up_high && raw_high == pull_down_high;
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "fem ldo=on csd=low raw={} pull_down={} pull_up={} agree={} verdict={} kind={} \
             confidence={}",
            level_str(raw_high),
            level_str(pull_down_high),
            level_str(pull_up_high),
            yes_no(agree),
            verdict.as_str(),
            verdict.fem_kind(),
            verdict.confidence()
        ),
    );
    if verdict == FemVerdict::Unknown {
        push_line(
            &mut out,
            "fem note=\"GPIO2 reads disagree: the line is floating or weakly driven, so the \
             FEM part is NOT identified. Treat as Unknown: no PA path, no TX\"",
        );
    }
    out
}

/// The `probe: fem ...` line when GPIO2 could not be read at all.
///
/// Still printed, so the log always carries a `fem` verdict line: an unreadable
/// identify line is `UNKNOWN` (no PA path), never a silently missing stage.
pub fn format_fem_unread(reason: &str) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        "fem raw=unread pull_down=unread pull_up=unread agree=n/a verdict=UNKNOWN \
         kind=Unknown confidence=none",
    );
    push_line(
        &mut out,
        &format!(
            "fem note=\"GPIO2 read failed: {} — treat as Unknown\"",
            one_line(reason)
        ),
    );
    out
}

// ── Vext ────────────────────────────────────────────────────────────────────

/// The `probe: vext ...` fact. `gpio36_high` is read back from the (active
/// LOW) Vext enable pin.
pub fn format_vext(gpio36_high: bool) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "vext enabled={} gpio36={} active_low=yes loads=quiesced_inputs",
            yes_no(!gpio36_high),
            level_str(gpio36_high)
        ),
    );
    if gpio36_high {
        push_line(
            &mut out,
            "vext WARNING gpio36=HIGH — the external rail is NOT enabled (active LOW)",
        );
    }
    out
}

// ── I2C ─────────────────────────────────────────────────────────────────────

/// `true` when the CHSC6x touch controller answered on the touch bus.
pub fn has_chsc6x(acked: &[u8]) -> bool {
    acked.contains(&CHSC6X_ADDR)
}

/// The SSD1306 address that answered, if any (bare board = SSD1306 OLED).
pub fn ssd1306_present(acked: &[u8]) -> Option<u8> {
    SSD1306_ADDRS
        .iter()
        .copied()
        .find(|addr| acked.contains(addr))
}

fn addr_list(acked: &[u8]) -> String {
    if acked.is_empty() {
        "none".to_string()
    } else {
        acked
            .iter()
            .map(|addr| format!("0x{addr:02X}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// The two lines for one scanned bus: what ACKed, and what that implies.
///
/// `bus` is a short stable name (`touch` / `oled`).
pub fn format_i2c_scan(bus: &str, sda: u8, scl: u8, acked: &[u8]) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "i2c bus={} sda={} scl={} acked={} count={}",
            one_line(bus),
            sda,
            scl,
            addr_list(acked),
            acked.len()
        ),
    );
    match bus {
        "touch" => {
            push_line(
                &mut out,
                &format!(
                    "i2c bus=touch CHSC6x@0x{:02X}={} touch_kit={}",
                    CHSC6X_ADDR,
                    if has_chsc6x(acked) { "FOUND" } else { "absent" },
                    if has_chsc6x(acked) {
                        "present"
                    } else {
                        "absent"
                    }
                ),
            );
        }
        "oled" => {
            let found = ssd1306_present(acked);
            push_line(
                &mut out,
                &format!(
                    "i2c bus=oled SSD1306@0x3C,0x3D={} bare_board_oled={}",
                    match found {
                        Some(addr) => format!("FOUND(0x{addr:02X})"),
                        None => "absent".to_string(),
                    },
                    if found.is_some() { "present" } else { "absent" }
                ),
            );
        }
        _ => {}
    }
    out
}

// ── GPIO45 ──────────────────────────────────────────────────────────────────

/// The informational GPIO45 read (touch INT on the kit, ESP32-S3 boot strap).
pub fn format_gpio45(high: bool) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "gpio45 level={} role=TouchInt strap=esp32s3_boot informational=yes driven=no",
            level_str(high)
        ),
    );
    out
}

// ── Panel ───────────────────────────────────────────────────────────────────

/// Whether the destructive-ish panel test may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelGate {
    /// Touch kit present, no bare-board OLED: run the panel test.
    Run,
    /// No CHSC6x on GPIO47/48: the kit is absent, do not touch SPI3.
    SkipNoTouch,
    /// An SSD1306 answered on GPIO17/18: bare board, panel wiring differs.
    SkipOled,
}

impl PanelGate {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::SkipNoTouch => "skip_no_touch",
            Self::SkipOled => "skip_oled_present",
        }
    }

    pub const fn reason(self) -> &'static str {
        match self {
            Self::Run => "CHSC6x 0x2E ACKed on 47/48 and no SSD1306 on 17/18 (touch kit confirmed)",
            Self::SkipNoTouch => "no 0x2E on 47/48: touch kit not detected, SPI3 panel not driven",
            Self::SkipOled => "SSD1306 found on 17/18: bare board, not the touch kit",
        }
    }
}

/// The gate: panel test only when the touch kit is present and no SSD1306 is.
pub fn panel_gate(touch_acked: &[u8], oled_acked: &[u8]) -> PanelGate {
    if ssd1306_present(oled_acked).is_some() {
        return PanelGate::SkipOled;
    }
    if has_chsc6x(touch_acked) {
        PanelGate::Run
    } else {
        PanelGate::SkipNoTouch
    }
}

/// `probe: panel gate=...` line. Printed before any SPI3 activity so the log
/// shows *why* the panel was (not) driven.
pub fn format_panel_gate(gate: PanelGate) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!("panel gate={} reason=\"{}\"", gate.as_str(), gate.reason()),
    );
    out
}

/// The `mipidsi` colour options the probe's panel test **actually drives**.
///
/// These are the probe's own settings, deliberately *not*
/// [`HELTEC_V4_TFT_KIT_PANEL`](crate::board::HELTEC_V4_TFT_KIT_PANEL)'s: a
/// measurement tool that inherits the value it is supposed to be checking
/// cannot tell "the panel is inverted" from "we asked it to invert". The
/// single source of truth is here — `firmware/src/heltec_probe.rs` passes
/// these to `Builder::color_order`/`.invert_colors` **and**
/// [`format_panel_wiring`] prints them from the same constants, so the log
/// cannot disagree with what was driven.
///
/// `Normal`/`Rgb` are also what the first probe run used: it only set
/// `.orientation(...)`, and `mipidsi`'s `Options::default()` takes
/// `ColorInversion::default() == Normal` (INVOFF) and
/// `ColorOrder::default() == Rgb`. That run's complemented colours are what
/// identified the panel as needing `Inverted`; recording `inversion=Normal`
/// in the log is what makes such a reading unambiguous next time.
pub const PROBE_PANEL_INVERSION: PanelInversion = PanelInversion::Normal;
/// See [`PROBE_PANEL_INVERSION`].
pub const PROBE_PANEL_COLOR_ORDER: PanelColorOrder = PanelColorOrder::Rgb;

/// The panel wiring the test uses (from the Heltec V4 R2 TFT-kit claim table),
/// plus the two driver settings that are otherwise invisible in the log.
///
/// `inversion=` and `color_order=` report [`PROBE_PANEL_INVERSION`] and
/// [`PROBE_PANEL_COLOR_ORDER`] — the values handed to the same `mipidsi`
/// builder — so a pasted log is self-describing: "red rendered cyan" means
/// something different under `inversion=Inverted` than under
/// `inversion=Normal`.
pub fn format_panel_wiring(variant: BoardVariant, fem: FemKind) -> String {
    use crate::board::Role;
    let gpio = |role| match variant.gpio_for(role, fem) {
        Some(gpio) => gpio.to_string(),
        None => "n/a".to_string(),
    };
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "panel wire spi3 sck={} mosi={} cs={} dc={} rst={} bl={} model=ST7789 \
             size=240x320 rotation=Deg90 wires=3 no_miso=yes inversion={} color_order={}",
            gpio(Role::LcdSck),
            gpio(Role::LcdMosi),
            gpio(Role::LcdCs),
            gpio(Role::LcdDc),
            gpio(Role::LcdRst),
            gpio(Role::LcdBacklight),
            PROBE_PANEL_INVERSION.as_str(),
            PROBE_PANEL_COLOR_ORDER.as_str(),
        ),
    );
    out
}

/// The "what was drawn" fact. Colours cycle full-screen, each phase carrying
/// a contrasting border plus a diagonal so colour order, inversion,
/// orientation and any partial-panel offset are all visible at once.
pub fn format_panel_drawn(pattern: &str) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "panel drawn={} each=full_screen+border+diagonal hold=last_frame flooding=no",
            one_line(pattern)
        ),
    );
    out
}

// ── Rotation probe ──────────────────────────────────────────────────────────
//
// The rotation stage answers a question the driver source cannot: what the
// ST7789 panel physically does while MADCTL changes mid-scan, and whether the
// `mipidsi` 0.8 stale-orientation trap can be seen on real hardware. It also
// prints the numbers that prove the staleness, so the owner's serial capture is
// evidence rather than an impression.

/// The facts `mipidsi` reports for the panel at one instant.
///
/// Deliberately a plain data type: `firmware-core` must not depend on
/// `mipidsi`, and the firmware side derives this from `size()` /
/// `orientation()` verbatim. After `Display::set_orientation` those two calls
/// keep returning the *builder's* orientation, so a post-switch value equal to
/// the pre-switch value is the defect being measured, not a bug in this type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RotationFacts {
    /// `OriginDimensions::size().width`.
    pub width: u32,
    /// `OriginDimensions::size().height`.
    pub height: u32,
    /// `Orientation::rotation.degree()` (0/90/180/270).
    pub rotation_deg: u16,
    /// `Orientation::mirrored`.
    pub mirrored: bool,
}

impl RotationFacts {
    fn describe(&self) -> String {
        format!(
            "size={}x{} orientation=Deg{} mirrored={}",
            self.width,
            self.height,
            self.rotation_deg,
            yes_no(self.mirrored)
        )
    }
}

/// The `probe: rotation reference ...` line: the asymmetric frame is on the
/// panel before any orientation change.
///
/// `font` and `method` are passed in so the log states what actually drew it
/// (the firmware renders `FONT_10X20` through `set_pixels`).
pub fn format_rotation_reference(facts: &RotationFacts, font: &str, method: &str) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "rotation reference {} corner_labels=TL,TR,BL,BR diagonal=TL-BR font={} \
             method={}",
            facts.describe(),
            one_line(font),
            one_line(method)
        ),
    );
    out
}

/// The pre-switch facts, before the first `set_orientation` call.
pub fn format_rotation_pre_switch(facts: &RotationFacts) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!("rotation pre_switch {}", facts.describe()),
    );
    out
}

/// The measured wall time of one `set_orientation` call (which is a single
/// MADCTL write on the wire).
pub fn format_rotation_set_orientation(
    target_deg: u16,
    target_width: u32,
    target_height: u32,
    duration_us: u64,
) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "rotation set_orientation target=Deg{target_deg} \
             expected_size={target_width}x{target_height} duration_us={duration_us}"
        ),
    );
    out
}

/// The immediately-post-switch facts, compared against the orientation that
/// was just requested.
///
/// `matches_target=no` is the observable stale-state proof: `mipidsi` 0.8's
/// `set_orientation` updates the driver's MADCTL copy and sends the command but
/// never updates `ModelOptions::orientation`, so `size()`, `orientation()` and
/// `bounding_box()` keep describing the old surface.
pub fn format_rotation_post_switch(actual: &RotationFacts, expected: &RotationFacts) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "rotation post_switch {} expected={}x{}/Deg{} matches_target={}",
            actual.describe(),
            expected.width,
            expected.height,
            expected.rotation_deg,
            yes_no(*actual == *expected)
        ),
    );
    out
}

/// One full repaint sent through `Display::set_pixels` (not
/// `fill_contiguous`) in the new orientation.
pub fn format_rotation_repaint(facts: &RotationFacts, duration_ms: u64) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "rotation repaint orientation=Deg{} size={}x{} method=set_pixels \
             duration_ms={duration_ms}",
            facts.rotation_deg, facts.width, facts.height
        ),
    );
    out
}

/// One probe of the clipping trap: an area that is inside the *real* panel but
/// outside the stale `bounding_box()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RotationTrap {
    /// Which switch this probe followed (`landscape_to_portrait` /
    /// `portrait_to_landscape`).
    pub direction: &'static str,
    /// Requested fill area as `(x, y, width, height)`.
    pub area: (i32, i32, u32, u32),
    /// What `display.bounding_box()` reported at that instant.
    pub stale_bound: (i32, i32, u32, u32),
    /// Whether the requested area's intersection with the stale bound is empty.
    pub would_clip: bool,
}

impl RotationTrap {
    /// Whether the PRE-ADR-0018-D5 production flush path would survive this
    /// trap. That path routed every line through `fill_contiguous`, so an
    /// empty intersection meant production silently dropped that line and
    /// every later one outside the stale box.
    ///
    /// Post-D5 the flush path calls `set_pixels` with a window validated
    /// against the active frame (`firmware/src/ui/display.rs::flush_line`),
    /// so it is not subject to this clip at all: the field keeps its name and
    /// meaning because it reports what the driver's clipping rule would do to
    /// the area the trap probes, and the probe's output line is quoted verbatim
    /// in `docs/adr/0018-heltec-ui-orientation.md` §"Evidence and
    /// reproducibility".
    pub const fn production_flush_safe(&self) -> bool {
        !self.would_clip
    }
}

fn rect_tuple(rect: (i32, i32, u32, u32)) -> String {
    format!("{},{} {}x{}", rect.0, rect.1, rect.2, rect.3)
}

/// The clipping-trap fact, including the explicit production-path verdict.
pub fn format_rotation_trap(trap: &RotationTrap) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "rotation trap direction={} area={} stale_bound={} would_clip={} \
             production_flush_safe={}",
            one_line(trap.direction),
            rect_tuple(trap.area),
            rect_tuple(trap.stale_bound),
            yes_no(trap.would_clip),
            yes_no(trap.production_flush_safe())
        ),
    );
    out
}

/// A deliberate hold at one orientation, so the owner can judge the switch's
/// visual transient against a known interval.
pub fn format_rotation_hold(facts: &RotationFacts, duration_ms: u32) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "rotation hold orientation=Deg{} duration_ms={duration_ms}",
            facts.rotation_deg
        ),
    );
    out
}

/// The timings the owner pastes into a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RotationSummary {
    /// Wall time of the landscape→portrait `set_orientation` call.
    pub set_orientation_us: u64,
    /// Full landscape repaint through `set_pixels`, after switching back.
    pub repaint_landscape_ms: u64,
    /// Full portrait repaint through `set_pixels`.
    pub repaint_portrait_ms: u64,
    /// The stale size/orientation reported after the portrait switch.
    pub stale: RotationFacts,
    /// Whether the trap probe was clipped by the stale bounding box.
    pub fill_contiguous_would_clip: bool,
}

/// The one-line, greppable rotation summary.
pub fn format_rotation_summary(summary: &RotationSummary) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "rotation set_orientation_us={} repaint_landscape_ms={} \
             repaint_portrait_ms={} stale_size={}x{} stale_orientation=Deg{} \
             fill_contiguous_would_clip={} production_flush_safe={}",
            summary.set_orientation_us,
            summary.repaint_landscape_ms,
            summary.repaint_portrait_ms,
            summary.stale.width,
            summary.stale.height,
            summary.stale.rotation_deg,
            yes_no(summary.fill_contiguous_would_clip),
            yes_no(!summary.fill_contiguous_would_clip)
        ),
    );
    out
}

/// The end of the rotation stage. The panel keeps the landscape frame and the
/// probe idles; `probe: done` follows from the main stage list.
pub fn format_rotation_done() -> String {
    let mut out = String::new();
    push_line(&mut out, "rotation done");
    out
}

// ── Failures / framing ──────────────────────────────────────────────────────

/// A stage failure. The probe never aborts on one: every later stage's result
/// is still useful.
pub fn format_failure(stage: &str, detail: &str) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!(
            "{} FAILED detail=\"{}\" continuing=yes",
            one_line(stage).trim(),
            one_line(detail)
        ),
    );
    out
}

/// A neutral per-stage note (e.g. "holding the last frame").
pub fn format_note(stage: &str, text: &str) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!("{} {}", one_line(stage).trim(), one_line(text)),
    );
    out
}

/// The final line. Its presence is how the owner knows boot got through every
/// stage (even when some stages failed).
pub fn format_done(failures: usize) -> String {
    let mut out = String::new();
    push_line(
        &mut out,
        &format!("done stages_failed={failures} reset=needed"),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::BoardVariant;

    const TFT: BoardVariant = BoardVariant::HeltecV4 {
        memory: MemoryVariant::R2,
        panel: crate::board::PanelVariant::TftKit,
    };

    fn lines(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    fn assert_contract(text: &str) {
        assert!(
            text.ends_with('\n'),
            "block must end with one newline: {text:?}"
        );
        for line in text.lines() {
            assert!(
                line.starts_with(LINE_PREFIX),
                "every line must start with {LINE_PREFIX:?}: {line:?}"
            );
            assert!(!line.contains('\r'), "no CR in {line:?}");
            assert!(
                !line.contains("probe: probe:"),
                "no doubled prefix in {line:?}"
            );
        }
    }

    #[test]
    fn fem_verdict_requires_unanimous_reads() {
        // Driven LOW by the FEM: GC1109, whatever pull is applied.
        assert_eq!(fem_verdict(false, false, false), FemVerdict::Gc1109);
        // Driven HIGH by the FEM: KCT8103L.
        assert_eq!(fem_verdict(true, true, true), FemVerdict::Kct8103L);

        // Floating: pull-down LOW, pull-up HIGH. Never a verdict.
        assert_eq!(fem_verdict(false, false, true), FemVerdict::Unknown);
        assert_eq!(fem_verdict(true, false, true), FemVerdict::Unknown);

        // Pull reads agree but the unpulled read does not: weak drive at best.
        assert_eq!(fem_verdict(true, false, false), FemVerdict::Unknown);
        assert_eq!(fem_verdict(false, true, true), FemVerdict::Unknown);

        // Every one of the eight combinations is covered by the rules above.
        for raw in [false, true] {
            for down in [false, true] {
                for up in [false, true] {
                    let verdict = fem_verdict(raw, down, up);
                    if raw == down && down == up {
                        assert_ne!(verdict, FemVerdict::Unknown);
                    } else {
                        assert_eq!(verdict, FemVerdict::Unknown);
                    }
                }
            }
        }
    }

    #[test]
    fn fem_verdict_maps_to_the_board_tables_runtime_kind() {
        assert_eq!(FemVerdict::Gc1109.fem_kind(), FemKind::Gc1109);
        assert_eq!(FemVerdict::Kct8103L.fem_kind(), FemKind::Kct8103L);
        assert_eq!(FemVerdict::Unknown.fem_kind(), FemKind::Unknown);
        // The unknown verdict must never look like a known, PA-capable part.
        assert!(!FemVerdict::Unknown.fem_kind().is_known());
        assert_eq!(FemVerdict::Unknown.confidence(), "none");
    }

    #[test]
    fn fem_line_reports_level_both_pull_reads_and_verdict() {
        let gc = format_fem(false, false, false);
        assert_contract(&gc);
        let line = lines(&gc).first().copied().unwrap();
        for expected in [
            "fem",
            "raw=LOW",
            "pull_down=LOW",
            "pull_up=LOW",
            "agree=yes",
            "verdict=GC1109",
            "kind=GC1109",
            "confidence=high",
        ] {
            assert!(
                line.contains(expected),
                "{expected:?} missing from {line:?}"
            );
        }

        let kct = format_fem(true, true, true);
        assert_contract(&kct);
        assert!(kct.contains("verdict=KCT8103L"));
        assert!(kct.contains("raw=HIGH"));

        let floating = format_fem(false, false, true);
        assert_contract(&floating);
        assert_eq!(lines(&floating).len(), 2, "floating case must add a note");
        assert!(floating.contains("agree=no"));
        assert!(floating.contains("verdict=UNKNOWN"));
        assert!(floating.contains("kind=Unknown"));
        assert!(floating.contains("floating"));
    }

    #[test]
    fn unreadable_gpio2_is_still_an_unknown_verdict() {
        let unread = format_fem_unread("ESP_ERR_INVALID_ARG\nodd");
        assert_contract(&unread);
        let first = lines(&unread)[0];
        assert!(first.contains("raw=unread"));
        assert!(first.contains("verdict=UNKNOWN"));
        assert!(first.contains("confidence=none"));
        assert_eq!(lines(&unread).len(), 2);
        assert!(unread.contains("GPIO2 read failed"));
        // Newlines in the runtime error must not split the line.
        assert_eq!(unread.matches('\n').count(), 2);
    }

    #[test]
    fn psram_verdict_answers_r2_vs_r8() {
        let two_mb = 2 * 1024 * 1024;
        let eight_mb = 8 * 1024 * 1024;
        assert_eq!(
            psram_verdict(MemoryVariant::R2, true, two_mb),
            PsramVerdict::MatchesConfigured
        );
        // 0 bytes / not initialised under a quad build: not an R2.
        assert_eq!(
            psram_verdict(MemoryVariant::R2, false, 0),
            PsramVerdict::NotInitialised
        );
        assert_eq!(
            psram_verdict(MemoryVariant::R2, true, 0),
            PsramVerdict::NotInitialised
        );
        assert_eq!(
            psram_verdict(MemoryVariant::R2, true, eight_mb),
            PsramVerdict::SizeMismatch
        );
        assert_eq!(
            psram_verdict(MemoryVariant::R8, true, eight_mb),
            PsramVerdict::MatchesConfigured
        );
    }

    #[test]
    fn psram_build_mode_classification_is_by_witness_value() {
        assert_eq!(
            PsramBuildMode::from_witness(Some("quad")),
            PsramBuildMode::Quad
        );
        assert_eq!(
            PsramBuildMode::from_witness(Some(" QUAD ")),
            PsramBuildMode::Quad
        );
        // An unset witness means a plain build in THIS repo, i.e. the octal
        // sdkconfig.defaults — not "unknown mode".
        assert_eq!(PsramBuildMode::from_witness(None), PsramBuildMode::Octal);
        assert_eq!(
            PsramBuildMode::from_witness(Some("octal")),
            PsramBuildMode::Octal
        );
        assert_eq!(
            PsramBuildMode::from_witness(Some("something-else")),
            PsramBuildMode::Unrecognised
        );

        assert!(PsramBuildMode::Quad.matches_configured(MemoryVariant::R2));
        assert!(!PsramBuildMode::Quad.matches_configured(MemoryVariant::R8));
        assert!(!PsramBuildMode::Octal.matches_configured(MemoryVariant::R2));
        // No probe build witnesses an octal/quad-octal match, so this must not
        // silently become "conclusive" for an R8-configured caller.
        assert!(!PsramBuildMode::Octal.matches_configured(MemoryVariant::R8));
        assert!(!PsramBuildMode::Unrecognised.matches_configured(MemoryVariant::R2));
        assert!(!PsramBuildMode::Unrecognised.matches_configured(MemoryVariant::R8));
    }

    #[test]
    fn psram_line_states_what_zero_mb_implies_in_a_quad_build() {
        let ok = format_psram(MemoryVariant::R2, Some("quad"), true, 2 << 20, 2 << 20);
        assert_contract(&ok);
        assert!(ok.contains("build_mode=quad"));
        assert!(ok.contains("initialized=yes"));
        assert!(ok.contains("size_mb=2"));
        assert!(ok.contains("verdict=MATCHES_CONFIGURED"));
        assert!(ok.contains("conclusive=yes"));
        assert!(ok.contains("this is the R2 memory part (ESP32-S3R2)"));

        // Quad build + 0 MB is evidence: the part cannot be the targeted R2.
        let absent = format_psram(MemoryVariant::R2, Some("quad"), false, 0, 0);
        assert_contract(&absent);
        assert!(absent.contains("initialized=no"));
        assert!(absent.contains("verdict=NOT_INITIALISED"));
        assert!(absent.contains("conclusive=yes"));
        assert!(
            absent.contains("OCTAL") && absent.contains("R8"),
            "0 MB in a quad build must name the octal/R8 implication: {absent}"
        );
        assert!(absent.contains("not a 2 MB quad R2"));
        // The confident note must never carry the inconclusive wording.
        assert!(!absent.contains("INCONCLUSIVE"));
        assert!(!absent.contains("says nothing"));
    }

    /// The defect this guards: without the quad overlay an R2 part reports
    /// 0 MB, so the old unconditional note ("almost certainly the 8 MB octal
    /// R8") inverted the answer for the most likely misinvocation. The note
    /// must now say "inconclusive" and must not name a memory part at all.
    #[test]
    fn psram_zero_mb_without_the_quad_overlay_is_inconclusive_and_never_names_r8() {
        for witness in [None, Some("octal"), Some("something-else")] {
            let out = format_psram(MemoryVariant::R2, witness, false, 0, 0);
            assert_contract(&out);
            assert!(out.contains("verdict=NOT_INITIALISED"));
            assert!(out.contains("conclusive=no"), "{witness:?}: {out}");
            // The note must state the limitation and the remedy.
            assert!(out.contains("INCONCLUSIVE"), "{witness:?}: {out}");
            assert!(
                out.contains("says nothing about which memory part"),
                "{witness:?}: {out}"
            );
            assert!(out.contains("build-heltec-probe.sh"), "{witness:?}: {out}");
            assert!(
                out.contains("sdkconfig.heltec-probe.defaults"),
                "{witness:?}: {out}"
            );

            // NEGATIVE assertions: the misleading conclusion must be absent.
            // Not just "softened" — the part names must not appear anywhere in
            // the block, so the previous inversion cannot be resurrected by
            // re-phrasing it elsewhere.
            assert!(
                !out.contains("R8"),
                "an inconclusive zero-MB reading must not name R8: {witness:?}: {out}"
            );
            assert!(
                !out.contains("R2"),
                "an inconclusive zero-MB reading must not name R2 either: {witness:?}: {out}"
            );
            let note = out
                .lines()
                .find(|line| line.contains("psram note="))
                .expect("note line");
            assert!(
                !note.contains("OCTAL") && !note.contains("almost certainly"),
                "the inconclusive note must not carry the R8 conclusion: {witness:?}: {note}"
            );
            // The build-mode warning still explains the octal default.
            assert!(out.contains("WARNING"), "{witness:?}: {out}");
        }
    }

    /// The note depends on the build mode, not on how the witness is spelled:
    /// every non-quad witness produces the same inconclusive text, and the
    /// quad build never produces it.
    #[test]
    fn psram_note_is_selected_by_build_mode_not_by_witness_spelling() {
        let unset = format_psram(MemoryVariant::R2, None, false, 0, 0);
        let octal = format_psram(MemoryVariant::R2, Some("octal"), false, 0, 0);
        let quad = format_psram(MemoryVariant::R2, Some("quad"), false, 0, 0);

        let note_of = |text: &str| {
            text.lines()
                .find(|line| line.contains("psram note="))
                .expect("note line")
                .to_string()
        };
        assert_eq!(note_of(&unset), note_of(&octal));
        assert_ne!(note_of(&unset), note_of(&quad));
        assert!(note_of(&quad).contains("OCTAL"));
        assert!(!note_of(&unset).contains("OCTAL"));
    }

    /// `SIZE_MISMATCH` is a measured fact (PSRAM initialised at N MB), so its
    /// wording must be identical in every build mode and always conclusive.
    #[test]
    fn psram_size_mismatch_wording_does_not_depend_on_build_mode() {
        let unset = format_psram(MemoryVariant::R2, None, true, 8 << 20, 8 << 20);
        let quad = format_psram(MemoryVariant::R2, Some("quad"), true, 8 << 20, 8 << 20);
        assert_contract(&unset);
        assert!(unset.contains("size_mb=8"));
        assert!(unset.contains("verdict=SIZE_MISMATCH"));
        assert!(unset.contains("conclusive=yes"));
        assert!(unset.contains("not the one this probe was built for"));
        let note_of = |text: &str| {
            text.lines()
                .find(|line| line.contains("psram note="))
                .expect("note line")
                .to_string()
        };
        assert_eq!(note_of(&unset), note_of(&quad));

        // The non-quad warning is scoped to a 0 MB reading: it must not tell
        // the reader to ignore the conclusive SIZE_MISMATCH right below it.
        assert!(unset.contains("a 0 MB reading is then NOT evidence"));
        assert!(
            !unset.contains("PSRAM results do NOT answer"),
            "warning must not blanket-disclaim conclusive size readings: {unset}"
        );
    }

    #[test]
    fn psram_warns_when_the_quad_overlay_was_not_used() {
        let unset = format_psram(MemoryVariant::R2, None, false, 0, 0);
        assert_contract(&unset);
        assert!(unset.contains("build_mode=unset"));
        assert!(unset.contains("WARNING"));
        assert!(unset.contains("build-heltec-probe.sh"));

        // An explicitly non-quad witness is just as unusable, so it warns too.
        let octal = format_psram(MemoryVariant::R2, Some("octal"), false, 0, 0);
        assert!(octal.contains("build_mode=octal"));
        assert!(octal.contains("WARNING"));

        // ... and the quad build does not warn.
        let quad = format_psram(MemoryVariant::R2, Some("quad"), false, 0, 0);
        assert!(!quad.contains("WARNING"));
    }

    #[test]
    fn i2c_scan_names_the_expected_parts() {
        let touch = format_i2c_scan("touch", 47, 48, &[0x2E]);
        assert_contract(&touch);
        assert!(touch.contains("sda=47 scl=48"));
        assert!(touch.contains("acked=0x2E"));
        assert!(touch.contains("CHSC6x@0x2E=FOUND"));
        assert!(touch.contains("touch_kit=present"));

        let empty = format_i2c_scan("touch", 47, 48, &[]);
        assert_contract(&empty);
        assert!(empty.contains("acked=none count=0"));
        assert!(empty.contains("touch_kit=absent"));

        let oled = format_i2c_scan("oled", 17, 18, &[0x3C, 0x50]);
        assert_contract(&oled);
        assert!(oled.contains("acked=0x3C,0x50 count=2"));
        assert!(oled.contains("bare_board_oled=present"));
        assert!(oled.contains("FOUND(0x3C)"));

        let oled_empty = format_i2c_scan("oled", 17, 18, &[]);
        assert!(oled_empty.contains("SSD1306@0x3C,0x3D=absent"));
        assert!(oled_empty.contains("bare_board_oled=absent"));

        assert!(has_chsc6x(&[0x2E]));
        assert!(!has_chsc6x(&[0x3C]));
        assert_eq!(ssd1306_present(&[0x2E, 0x3D]), Some(0x3D));
        assert_eq!(ssd1306_present(&[0x2E]), None);
    }

    #[test]
    fn panel_only_runs_for_a_touch_kit_without_an_oled() {
        assert_eq!(panel_gate(&[0x2E], &[]), PanelGate::Run);
        assert_eq!(panel_gate(&[], &[]), PanelGate::SkipNoTouch);
        assert_eq!(panel_gate(&[], &[0x3C]), PanelGate::SkipOled);
        // OLED wins even when the touch controller also answered.
        assert_eq!(panel_gate(&[0x2E], &[0x3D]), PanelGate::SkipOled);

        let run = format_panel_gate(PanelGate::Run);
        assert_contract(&run);
        assert!(run.contains("gate=run"));
        let skip = format_panel_gate(PanelGate::SkipOled);
        assert!(skip.contains("gate=skip_oled_present"));
        assert!(skip.contains("SSD1306"));
    }

    #[test]
    fn panel_wiring_comes_from_the_tft_kit_table() {
        let wire = format_panel_wiring(TFT, FemKind::Unknown);
        assert_contract(&wire);
        for expected in [
            "sck=17",
            "mosi=33",
            "cs=15",
            "dc=16",
            "rst=18",
            "bl=21",
            "size=240x320",
            "rotation=Deg90",
            "no_miso=yes",
            "inversion=Normal",
            "color_order=Rgb",
        ] {
            assert!(
                wire.contains(expected),
                "{expected:?} missing from {wire:?}"
            );
        }
        // The whole line is a log contract: the owner pastes serial output and
        // greps it, so a field may not quietly vanish or move. Pin it whole.
        assert_eq!(
            lines(&wire),
            vec![
                "probe: panel wire spi3 sck=17 mosi=33 cs=15 dc=16 rst=18 bl=21 \
                 model=ST7789 size=240x320 rotation=Deg90 wires=3 no_miso=yes \
                 inversion=Normal color_order=Rgb"
            ],
            "panel wiring line changed shape"
        );
    }

    /// The panel line must state the polarity and channel order the probe
    /// actually drove, from the same constants the builder uses.
    ///
    /// Without those two fields the line is unreadable as evidence: "red
    /// rendered cyan" means opposite things under `inversion=Normal` and
    /// `inversion=Inverted`, and the run that produced this project's wrong
    /// `Normal` table entry was read exactly that ambiguously.
    #[test]
    fn panel_wiring_reports_the_polarity_the_probe_drives() {
        let wire = format_panel_wiring(TFT, FemKind::Unknown);
        assert_contract(&wire);
        let line = lines(&wire)[0];
        assert!(
            line.contains(&format!("inversion={}", PROBE_PANEL_INVERSION.as_str())),
            "inversion= field does not match PROBE_PANEL_INVERSION: {line:?}"
        );
        assert!(
            line.contains(&format!("color_order={}", PROBE_PANEL_COLOR_ORDER.as_str())),
            "color_order= field does not match PROBE_PANEL_COLOR_ORDER: {line:?}"
        );

        // The two spellings the contract allows, pinned so a rename is caught.
        assert_eq!(PROBE_PANEL_INVERSION.as_str(), "Normal");
        assert_eq!(PROBE_PANEL_COLOR_ORDER.as_str(), "Rgb");

        // The probe deliberately does NOT inherit the board profile: it is the
        // instrument, and an instrument that copies the value under test
        // proves nothing. If the probe ever follows the profile instead,
        // rewrite this assertion and the doc on `PROBE_PANEL_INVERSION`
        // together — do not just flip it.
        let profile = TFT.panel_profile().expect("TFT kit has a panel profile");
        assert_eq!(profile.inversion, PanelInversion::Inverted);
        assert_ne!(
            profile.inversion, PROBE_PANEL_INVERSION,
            "probe polarity now matches the board profile; update the probe's \
             doc and this test deliberately"
        );
    }

    #[test]
    fn chip_line_names_model_revision_flash_and_mac() {
        let facts = ChipFacts {
            model: 9,
            revision: 2,
            cores: 2,
            flash_bytes: 16 * 1024 * 1024,
            mac: [0xAA, 0xBB, 0xCC, 0x01, 0x02, 0x03],
        };
        let chip = format_chip(&facts);
        assert_contract(&chip);
        let line = lines(&chip)[0];
        for expected in [
            "model=ESP32-S3",
            "revision=v0.2",
            "cores=2",
            "flash_mb=16",
            "mac=AA:BB:CC:01:02:03",
        ] {
            assert!(
                line.contains(expected),
                "{expected:?} missing from {line:?}"
            );
        }
        assert_eq!(chip_model_name(9), "ESP32-S3");
        assert_eq!(chip_model_name(0xdead), "UNRECOGNISED");
        assert_eq!(revision_str(0), "v0.0");
        assert_eq!(revision_str(102), "v1.2");
    }

    #[test]
    fn header_names_the_build_and_the_expected_parts() {
        let header = format_header("abc1234-dirty", TFT);
        assert_contract(&header);
        let all = lines(&header).join("\n");
        assert!(all.contains("build=heltec-probe"));
        assert!(all.contains("version=\"abc1234-dirty\""));
        assert!(all.contains("target_board=\"Heltec V4 R2 TftKit\""));
        assert!(all.contains("flash=16MB"));
        assert!(all.contains("psram=2-mb-quad"));
        assert!(all.contains("GC1109") && all.contains("KCT8103L"));
        assert!(all.contains("radio=never_initialised"));
        assert!(all.contains("tx=impossible"));
        assert!(all.contains("gpio5=untouched"));
    }

    #[test]
    fn vext_line_reflects_the_active_low_level() {
        let on = format_vext(false);
        assert_contract(&on);
        assert!(on.contains("enabled=yes"));
        assert!(on.contains("gpio36=LOW"));

        let off = format_vext(true);
        assert_contract(&off);
        assert!(off.contains("enabled=no"));
        assert!(off.contains("WARNING"));
    }

    #[test]
    fn gpio45_line_is_informational_only() {
        let line = format_gpio45(true);
        assert_contract(&line);
        assert!(line.contains("gpio45 level=HIGH"));
        assert!(line.contains("informational=yes"));
        assert!(line.contains("driven=no"));
    }

    #[test]
    fn failures_are_single_line_and_never_abort_the_probe() {
        let failure = format_failure("i2c bus=touch", "ESP_ERR_TIMEOUT\nno ack");
        assert_contract(&failure);
        assert_eq!(lines(&failure).len(), 1);
        assert!(failure.contains("FAILED"));
        assert!(failure.contains("continuing=yes"));
        assert!(!failure.contains('\n') || failure.ends_with('\n'));

        let done = format_done(2);
        assert_contract(&done);
        assert!(done.contains("done stages_failed=2"));
    }

    #[test]
    fn panel_drawn_line_is_one_fact() {
        let drawn = format_panel_drawn("red,green,blue,white");
        assert_contract(&drawn);
        assert_eq!(lines(&drawn).len(), 1);
        assert!(drawn.contains("red,green,blue,white"));
        assert!(drawn.contains("flooding=no"));
    }

    fn landscape() -> RotationFacts {
        RotationFacts {
            width: 320,
            height: 240,
            rotation_deg: 90,
            mirrored: false,
        }
    }

    fn portrait() -> RotationFacts {
        RotationFacts {
            width: 240,
            height: 320,
            rotation_deg: 0,
            mirrored: false,
        }
    }

    #[test]
    fn rotation_reference_and_pre_switch_name_the_drawn_frame() {
        let reference = format_rotation_reference(&landscape(), "FONT_10X20", "set_pixels");
        assert_contract(&reference);
        for expected in [
            "size=320x240",
            "orientation=Deg90",
            "corner_labels=TL,TR,BL,BR",
            "diagonal=TL-BR",
            "font=FONT_10X20",
            "method=set_pixels",
        ] {
            assert!(
                reference.contains(expected),
                "{expected:?} missing from {reference:?}"
            );
        }

        let pre = format_rotation_pre_switch(&landscape());
        assert_contract(&pre);
        assert_eq!(
            lines(&pre),
            vec!["probe: rotation pre_switch size=320x240 orientation=Deg90 mirrored=no"]
        );
    }

    #[test]
    fn rotation_post_switch_marks_the_stale_facts() {
        // What mipidsi 0.8 actually reports after `set_orientation(Deg0)`:
        // the builder's Deg90 facts, unchanged.
        let post = format_rotation_post_switch(&landscape(), &portrait());
        assert_contract(&post);
        assert_eq!(
            lines(&post),
            vec![
                "probe: rotation post_switch size=320x240 orientation=Deg90 mirrored=no \
                 expected=240x320/Deg0 matches_target=no"
            ]
        );

        // A driver that updated its options would report the target. The
        // formatter must distinguish the two, or the probe cannot prove
        // anything on hardware.
        let matching = format_rotation_post_switch(&portrait(), &portrait());
        assert!(matching.contains("matches_target=yes"));
    }

    #[test]
    fn rotation_set_orientation_and_repaint_report_units() {
        let switch = format_rotation_set_orientation(0, 240, 320, 87);
        assert_contract(&switch);
        assert_eq!(
            lines(&switch),
            vec![
                "probe: rotation set_orientation target=Deg0 expected_size=240x320 \
                 duration_us=87"
            ]
        );

        let repaint = format_rotation_repaint(&portrait(), 31);
        assert_contract(&repaint);
        assert_eq!(
            lines(&repaint),
            vec![
                "probe: rotation repaint orientation=Deg0 size=240x320 method=set_pixels \
                 duration_ms=31"
            ]
        );
    }

    #[test]
    fn rotation_trap_states_the_production_flush_verdict() {
        let clipped = RotationTrap {
            direction: "landscape_to_portrait",
            area: (0, 240, 240, 1),
            stale_bound: (0, 0, 320, 240),
            would_clip: true,
        };
        let line = format_rotation_trap(&clipped);
        assert_contract(&line);
        assert_eq!(
            lines(&line),
            vec![
                "probe: rotation trap direction=landscape_to_portrait area=0,240 240x1 \
                 stale_bound=0,0 320x240 would_clip=yes production_flush_safe=no"
            ]
        );
        assert!(!clipped.production_flush_safe());

        let inside = RotationTrap {
            direction: "portrait_to_landscape",
            area: (0, 0, 320, 240),
            stale_bound: (0, 0, 320, 240),
            would_clip: false,
        };
        let line = format_rotation_trap(&inside);
        assert!(line.contains("would_clip=no"));
        assert!(line.contains("production_flush_safe=yes"));
    }

    #[test]
    fn rotation_hold_and_summary_are_greppable() {
        let hold = format_rotation_hold(&portrait(), 3000);
        assert_contract(&hold);
        assert_eq!(
            lines(&hold),
            vec!["probe: rotation hold orientation=Deg0 duration_ms=3000"]
        );

        let summary = format_rotation_summary(&RotationSummary {
            set_orientation_us: 87,
            repaint_landscape_ms: 31,
            repaint_portrait_ms: 34,
            stale: landscape(),
            fill_contiguous_would_clip: true,
        });
        assert_contract(&summary);
        assert_eq!(
            lines(&summary),
            vec![
                "probe: rotation set_orientation_us=87 repaint_landscape_ms=31 \
                 repaint_portrait_ms=34 stale_size=320x240 stale_orientation=Deg90 \
                 fill_contiguous_would_clip=yes production_flush_safe=no"
            ]
        );

        let done = format_rotation_done();
        assert_contract(&done);
        assert_eq!(lines(&done), vec!["probe: rotation done"]);
    }
}
