// SPDX-License-Identifier: GPL-3.0-only
//! Host-run drift guard for the `slint!{}` markup copies in `ui_sim`.
//!
//! # Why this exists
//!
//! Several `ui_sim` render rigs exist precisely because
//! `firmware/src/ui/screens/*.rs` cannot be compiled on the host (the
//! `firmware` crate cross-compiles for `xtensa-esp32s3-espidf`; see
//! `ui_sim/src/lib.rs`'s module doc). Each of those rigs therefore contains
//! a **hand-copied** `slint::slint!{}` block lifted from the real screen —
//! and until this guard existed, nothing checked that the copy still
//! matched. Editing `firmware/src/ui/screens/contact_list.rs` changed
//! nothing in `cargo test -p ui_sim`, and nothing in the committed
//! screenshots either: the sim kept rendering the old markup, and a
//! golden-image/hash gate over `ui_sim` alone would happily certify the
//! stale copy as "unchanged".
//!
//! This module closes that gap from the other side: it extracts the
//! `slint!{}` block from each firmware screen and compares its markup
//! text (line for line, after the normalisations below) with the
//! corresponding rig's hand-copied block. The firmware screen is the
//! **source of truth**; when the two disagree, the rig is wrong until it is
//! synchronised from the firmware file.
//!
//! # What is normalised (and what is NOT)
//!
//! The normaliser only erases *presentation* differences that cannot affect
//! rendering:
//!
//! - comments (`//` and `/* */`) are stripped, including doc comments;
//! - indentation/trailing whitespace/blank lines are removed and internal
//!   whitespace runs collapse to one space (string-literal contents are
//!   preserved byte-for-byte).
//!
//! Everything else is compared literally. In particular this is deliberately
//! **not** a token-subset or "semantic" comparison: a changed literal, a
//! reordered property, a dropped `animate` block, or a different component
//! body is drift and fails the check.
//!
//! # Documented per-rig substitutions
//!
//! A few rigs genuinely cannot use the firmware block verbatim:
//!
//! - **Import paths.** The inline `slint!` macro resolves `import` /
//!   `@image-url` paths relative to the file that invokes it. Firmware's
//!   screens live in `firmware/src/ui/screens/`, the rigs in `ui_sim/src/`,
//!   so the same import necessarily has a different relative path. One
//!   generic, documented rewrite maps `"../<name>.slint"` to
//!   `"../../firmware/src/ui/<name>.slint"`.
//!
//!   This also covers the SHARED COMPONENT layer: since the `ContactRow` /
//!   `MessageBubble` extraction (`firmware/src/ui/contact_row.slint`,
//!   `message_bubble.slint`), a screen and its rig both `import` the same
//!   component instead of each declaring a copy, and this rewrite is the only
//!   difference that produces. No substitution or allow-list entry is needed
//!   for a component instantiation — and where markup IS shared that way, the
//!   guard no longer *has* to cover it, because the two sides compile the same
//!   bytes.
//! - **Backdrop image binding.** The real screens take a Rust-shared
//!   `Image` through an `in property <image> backdrop_image;`; a
//!   single-consumer host-sim rig binds the same asset literal directly
//!   (`@image-url(...)`) instead of re-implementing the shared-image
//!   plumbing. This is a documented per-rig substitution, not silently
//!   ignored.
//! - **Explicitly documented omissions.** `lock_screen` deliberately drops
//!   the `SpaceBackdrop`/`reveal_opacity` layers (see that module's doc —
//!   both are proven elsewhere and the fade would make every render timing
//!   dependent), and `splash_lineart` pins a literal version string instead
//!   of tracking the release version.
//! - **Deliberately unported pipeline.** `compose_promo` keeps the
//!   bitmap-font `Text` emoji cell instead of the real screen's colour
//!   `Image` cell; the firmware's build-time colour-emoji raster pipeline
//!   has no host-native path yet (see that module's "Known, deliberate
//!   residual drift" doc). Recorded here as an explicit exemption rather
//!   than relaxed away.
//!
//! Every substitution is an exact, contiguous sequence of normalised lines
//! listed in a [`Substitution`] below with its own comment. If a
//! substitution stops matching (because the firmware block changed), the
//! check FAILS — an exemption that no longer applies must be removed or
//! updated, it can never silently widen. This follows this crate's
//! "parse gap = NO-GO" doctrine.
//!
//! # Screens with no full-markup copy
//!
//! `admin_menu.rs`, `gps_status.rs`, `pin_entry.rs`, and `unprovisioned.rs`
//! have no full-copy render rig (`gps_status_rows` is a narrow
//! `StatusRow`-only proof, `HostSimUi` is deliberately not a mirror). They
//! are listed in [`NO_FULL_COPY_RIG`] with a reason so that adding a new
//! screen cannot quietly bypass this guard: a `slint!{}` block in a screen
//! file that is neither bound nor allow-listed is reported as a violation.
//!
//! # Wiring
//!
//! Like every other guard in this crate, [`check`] runs both as a
//! `#[test]` (`cargo test -p xtask` / `cargo test --workspace`) and in the
//! `cargo run -p xtask --bin xtask` battery CI runs directly for
//! firmware-only PRs.

use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

/// Directory (relative to the repo root) holding the firmware screens.
pub const SCREENS_DIR: &str = "firmware/src/ui/screens";

/// One documented, explicit difference between a firmware screen's
/// `slint!{}` block and its `ui_sim` copy.
///
/// `firmware` and `rig` are exact, contiguous sequences of **normalised**
/// lines (comments stripped, whitespace collapsed — see [`normalize`]).
/// `rig` may be empty (a pure omission). The `why` text is used in failure
/// messages so an operator can see which exemption broke.
pub struct Substitution {
    /// Why this difference is legitimate, in one sentence.
    pub why: &'static str,
    /// The exact firmware-side line sequence to replace.
    pub firmware: &'static [&'static str],
    /// The exact rig-side line sequence to substitute in its place.
    pub rig: &'static [&'static str],
}

/// How one firmware screen maps to one `ui_sim` rig containing a copy of
/// its `slint!{}` block.
struct Binding {
    screen: &'static str,
    rig: &'static str,
    substitutions: &'static [&'static Substitution],
}

// ── Shared substitutions ──────────────────────────────────────────────────

/// The host-sim rigs bind the full-window starfield with a compile-time
/// `@image-url(...)` instead of taking the real screen's Rust-shared
/// `backdrop_image` property. See the module doc's "Backdrop image binding".
const BACKDROP_PROPERTY_OMITTED: Substitution = Substitution {
    why: "real screen receives a Rust-shared backdrop Image; the single-consumer \
          host-sim rig binds the same asset literal directly",
    firmware: &["in property <image> backdrop_image;"],
    rig: &[],
};

/// Firmware's `SpaceBackdrop { source: backdrop_image; }` becomes the
/// equivalent compile-time asset literal in the rig.
const BACKDROP_LITERAL_BOUND: Substitution = Substitution {
    why: "real screen receives a Rust-shared backdrop Image; the single-consumer \
          host-sim rig binds the same asset literal directly",
    firmware: &["SpaceBackdrop { source: backdrop_image; }"],
    rig: &[
        "SpaceBackdrop { source: @image-url(\"../../firmware/assets/space/starfield_full.png\"); }",
    ],
};

// ── contact_list.rs -> contact_list_promo.rs ─────────────────────────────

const CONTACT_LIST_SUBS: &[&Substitution] = &[&BACKDROP_PROPERTY_OMITTED, &BACKDROP_LITERAL_BOUND];

// ── message_view.rs -> message_view_promo.rs ─────────────────────────────

const MESSAGE_VIEW_SUBS: &[&Substitution] = &[&BACKDROP_PROPERTY_OMITTED, &BACKDROP_LITERAL_BOUND];

// ── message_view_portrait.rs -> message_view_portrait_promo.rs ──────────

/// The portrait compositions bind the full-window backdrop with an explicit
/// frame-sized box (240x320) rather than inheriting `SpaceBackdrop`'s
/// landscape 320x240 default, so the rig's literal is bound inside that
/// multi-line block instead of on one line.
const PORTRAIT_BACKDROP_LITERAL_BOUND: Substitution = Substitution {
    why: "real screen receives a Rust-shared backdrop Image; the single-consumer \
          host-sim rig binds the same asset literal directly",
    firmware: &[
        "SpaceBackdrop {",
        "source: backdrop_image;",
        "width: parent.width;",
        "height: parent.height;",
        "}",
    ],
    rig: &[
        "SpaceBackdrop {",
        "source: @image-url(\"../../firmware/assets/space/starfield_full.png\");",
        "width: parent.width;",
        "height: parent.height;",
        "}",
    ],
};

const PORTRAIT_BACKDROP_SUBS: &[&Substitution] =
    &[&BACKDROP_PROPERTY_OMITTED, &PORTRAIT_BACKDROP_LITERAL_BOUND];

// ── compose.rs -> compose_promo.rs ───────────────────────────────────────

/// `meshcadet-emoji-picker-color-cells` swapped the real screen's
/// bitmap-font `Text` cell for a decoded colour `Image` built by
/// `firmware/build_emoji_color.rs` (an ESP-IDF build-script + TTF
/// quantisation pipeline with no host-native `ui_sim` path yet). The promo
/// rig keeps the pre-swap `Text` rendering. Both halves of the divergence
/// are listed so the surrounding `EmojiPickerGrid` markup is still
/// compared literally.
const COMPOSE_EMOJI_IMAGE_FIELD: Substitution = Substitution {
    why: "colour-emoji raster pipeline is firmware-build-only; see \
          ui_sim::compose_promo's \"Known, deliberate residual drift\" doc",
    firmware: &["emoji_image: image,"],
    rig: &[],
};

const COMPOSE_EMOJI_CELL: Substitution = Substitution {
    why: "colour-emoji raster pipeline is firmware-build-only; the rig keeps the \
          previous bitmap-font Text cell (never opened in the promo capture)",
    firmware: &[
        "Image {",
        "source: cell.emoji_image;",
        "width: 20px;",
        "height: 20px;",
        "image-fit: contain;",
        "}",
    ],
    rig: &[
        "Text {",
        "text: cell.codepoint_str;",
        "font-size: Theme.icon-lg;",
        "horizontal-alignment: center;",
        "vertical-alignment: center;",
        "}",
    ],
};

const COMPOSE_SUBS: &[&Substitution] = &[
    &BACKDROP_PROPERTY_OMITTED,
    &BACKDROP_LITERAL_BOUND,
    &COMPOSE_EMOJI_IMAGE_FIELD,
    &COMPOSE_EMOJI_CELL,
];

// ── compose_heltec.rs -> compose_heltec_promo.rs ─────────────────────────
//
// The Heltec composition imports `OnScreenKeyboard` from the real
// `firmware/src/ui/osk.slint` (so the key grid has one implementation, not a
// rig copy), and otherwise differs only in the shared backdrop binding every
// full-copy rig makes. No picker exemption is needed: this composition has no
// emoji-picker overlay (see the screen's own module doc).
const COMPOSE_HELTEC_SUBS: &[&Substitution] =
    &[&BACKDROP_PROPERTY_OMITTED, &BACKDROP_LITERAL_BOUND];

// ── lock.rs -> lock_screen.rs ────────────────────────────────────────────

/// The lock rig deliberately omits `SpaceBackdrop`/`reveal_opacity` — see
/// `ui_sim::lock_screen`'s module doc (backdrop compositing and the fade
/// are proven by sibling rigs; dropping the fade also makes every render
/// deterministic with no animation-settling window).
const LOCK_IMPORT_WITHOUT_BACKDROP: Substitution = Substitution {
    why: "lock_screen omits the SpaceBackdrop layer by design (proven by \
          list_pane_backdrop/splash_lineart); see its module doc",
    firmware: &[
        "import { CrescentMoon, SpaceBackdrop } from \"../../firmware/src/ui/motifs.slint\";",
    ],
    rig: &["import { CrescentMoon } from \"../../firmware/src/ui/motifs.slint\";"],
};

const LOCK_BACKDROP_OMITTED: Substitution = Substitution {
    why: "lock_screen omits the SpaceBackdrop layer by design; see its module doc",
    firmware: &["SpaceBackdrop { source: backdrop_image; }"],
    rig: &[],
};

const LOCK_REVEAL_OMITTED: Substitution = Substitution {
    why: "lock_screen omits the reveal_opacity one-shot fade by design (keeps \
          every render deterministic); see its module doc",
    firmware: &[
        "in-out property <float> reveal_opacity: 0;",
        "animate reveal_opacity { duration: 200ms; easing: ease-out; }",
        "init => { self.reveal_opacity = 1.0; }",
    ],
    rig: &[],
};

const LOCK_REVEAL_BINDING_OMITTED: Substitution = Substitution {
    why: "lock_screen omits the reveal_opacity one-shot fade by design; see its module doc",
    firmware: &["opacity: reveal_opacity;"],
    rig: &[],
};

const LOCK_SUBS: &[&Substitution] = &[
    &LOCK_IMPORT_WITHOUT_BACKDROP,
    &BACKDROP_PROPERTY_OMITTED,
    &LOCK_BACKDROP_OMITTED,
    &LOCK_REVEAL_OMITTED,
    &LOCK_REVEAL_BINDING_OMITTED,
];

// ── splash.rs -> splash_promo.rs / splash_lineart.rs ─────────────────────

const SPLASH_PROMO_SUBS: &[&Substitution] = &[&BACKDROP_PROPERTY_OMITTED, &BACKDROP_LITERAL_BOUND];

/// `splash_lineart` renders at a fixed, pinned version string ("v1.2.3")
/// rather than tracking the release version — the geometry proof does not
/// care which characters the version line holds, and a pinned value keeps
/// that rig's output independent of a `CARGO_PKG_VERSION` bump.
const SPLASH_LINEART_VERSION_PINNED: Substitution = Substitution {
    why: "splash_lineart pins a fixed version string so its geometry proof does \
          not track the release/Cargo version",
    firmware: &["in property <string> version_str: \"\";"],
    rig: &["in property <string> version_str: \"v1.2.3\";"],
};

const SPLASH_LINEART_SUBS: &[&Substitution] = &[
    &BACKDROP_PROPERTY_OMITTED,
    &BACKDROP_LITERAL_BOUND,
    &SPLASH_LINEART_VERSION_PINNED,
];

/// Every firmware screen whose full `slint!{}` block is hand-copied into a
/// `ui_sim` rig, and the exact substitutions that copy is allowed to make.
const BINDINGS: &[Binding] = &[
    Binding {
        screen: "contact_list.rs",
        rig: "contact_list_promo.rs",
        substitutions: CONTACT_LIST_SUBS,
    },
    Binding {
        screen: "contact_list_portrait.rs",
        rig: "contact_list_portrait_promo.rs",
        substitutions: CONTACT_LIST_SUBS,
    },
    Binding {
        screen: "message_view.rs",
        rig: "message_view_promo.rs",
        substitutions: MESSAGE_VIEW_SUBS,
    },
    Binding {
        screen: "message_view_portrait.rs",
        rig: "message_view_portrait_promo.rs",
        substitutions: PORTRAIT_BACKDROP_SUBS,
    },
    Binding {
        screen: "pin_entry_portrait.rs",
        rig: "pin_entry_portrait_promo.rs",
        substitutions: PORTRAIT_BACKDROP_SUBS,
    },
    Binding {
        screen: "lock_portrait.rs",
        rig: "lock_portrait_promo.rs",
        substitutions: PORTRAIT_BACKDROP_SUBS,
    },
    Binding {
        screen: "gps_status_portrait.rs",
        rig: "gps_status_portrait_promo.rs",
        substitutions: PORTRAIT_BACKDROP_SUBS,
    },
    Binding {
        screen: "admin_menu_portrait.rs",
        rig: "admin_menu_portrait_promo.rs",
        substitutions: PORTRAIT_BACKDROP_SUBS,
    },
    Binding {
        screen: "splash_portrait.rs",
        rig: "splash_portrait_promo.rs",
        substitutions: PORTRAIT_BACKDROP_SUBS,
    },
    Binding {
        screen: "unprovisioned_portrait.rs",
        rig: "unprovisioned_portrait_promo.rs",
        substitutions: PORTRAIT_BACKDROP_SUBS,
    },
    Binding {
        screen: "compose.rs",
        rig: "compose_promo.rs",
        substitutions: COMPOSE_SUBS,
    },
    Binding {
        screen: "compose_heltec.rs",
        rig: "compose_heltec_promo.rs",
        substitutions: COMPOSE_HELTEC_SUBS,
    },
    Binding {
        screen: "lock.rs",
        rig: "lock_screen.rs",
        substitutions: LOCK_SUBS,
    },
    Binding {
        screen: "splash.rs",
        rig: "splash_promo.rs",
        substitutions: SPLASH_PROMO_SUBS,
    },
    Binding {
        screen: "splash.rs",
        rig: "splash_lineart.rs",
        substitutions: SPLASH_LINEART_SUBS,
    },
];

/// Screens that have no full-markup render rig at all, with the reason.
/// Deliberately explicit: a new screen file must be bound or allow-listed
/// here, never silently skipped.
const NO_FULL_COPY_RIG: &[(&str, &str)] = &[
    (
        "admin_menu.rs",
        "no ui_sim rig renders this screen (it is exercised by firmware-core's \
         own host tests and the HIL pass, not a screenshot rig)",
    ),
    (
        "gps_status.rs",
        "only the narrow StatusRow-only proof in ui_sim/src/gps_status_rows.rs \
         exists, not a full-block copy",
    ),
    ("pin_entry.rs", "no ui_sim rig renders this screen"),
    (
        "unprovisioned.rs",
        "ui_sim's HostSimUi deliberately renders a narrow image-embedding proof, \
         not a full-screen mirror (see ui_sim/src/lib.rs's module doc)",
    ),
];

/// One drift-guard failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Human-readable description, already naming both files and the first
    /// differing region where applicable.
    pub detail: String,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// One `slint!{}` block found in a source file.
#[derive(Debug, Clone)]
struct Block {
    /// 1-based source line of the block's opening `{`.
    open_line: usize,
    /// The text between the outer braces.
    body: String,
}

/// Extract every `slint! { ... }` block from `src`, in source order.
///
/// Runs over [`crate::tokenize`]'s comment/string-blanked text so a
/// `slint!` spelling inside a doc comment is never mistaken for a macro
/// invocation, then slices the ORIGINAL source (via char offsets, since the
/// masked text is ASCII-only while the original may contain multibyte
/// markup text).
fn extract_blocks(src: &str) -> Vec<Block> {
    let masked = crate::tokenize(src).masked;
    let re = Regex::new(r"\bslint\s*!\s*\{").unwrap();
    let chars: Vec<char> = src.chars().collect();
    let masked_chars: Vec<char> = masked.chars().collect();

    let mut blocks = Vec::new();
    for m in re.find_iter(&masked) {
        // Byte offset in the ASCII-only masked text == char offset.
        let open = m.end() - 1;
        let mut depth = 0usize;
        let mut close = None;
        for (idx, &c) in masked_chars.iter().enumerate().skip(open) {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            continue;
        };
        let open_line = chars[..open].iter().filter(|&&c| c == '\n').count() + 1;
        let body = chars[open + 1..close].iter().collect();
        blocks.push(Block { open_line, body });
    }
    blocks
}

/// Strip `//` and `/* */` comments while preserving string literals (and
/// every newline, so line numbers stay meaningful).
fn strip_comments(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        if c == '/' && i + 1 < n && chars[i + 1] == '/' {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < n && !(chars[i] == '*' && chars[i + 1] == '/') {
                if chars[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        if c == '"' {
            out.push(c);
            i += 1;
            while i < n {
                let sc = chars[i];
                out.push(sc);
                i += 1;
                if sc == '\\' && i < n {
                    out.push(chars[i]);
                    i += 1;
                } else if sc == '"' {
                    break;
                }
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Collapse whitespace runs outside string literals to one space, then trim.
fn collapse_ws(line: &str) -> String {
    let mut out = String::new();
    let mut in_string = false;
    let mut escape = false;
    let mut pending_space = false;
    for c in line.chars() {
        if in_string {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            in_string = true;
            out.push(c);
            continue;
        }
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        out.push(c);
    }
    out.trim().to_string()
}

/// A normalised markup line plus the 1-based source line it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NormLine {
    text: String,
    /// 1-based source line; `None` for a line injected by an allow-listed
    /// substitution (it has no firmware-source counterpart).
    line: Option<usize>,
}

/// Normalise one block into comparable lines: comments removed, whitespace
/// collapsed, blank lines dropped, source line numbers retained.
fn normalize(block: &Block) -> Vec<NormLine> {
    strip_comments(&block.body)
        .split('\n')
        .enumerate()
        .filter_map(|(idx, raw)| {
            let text = collapse_ws(raw);
            if text.is_empty() {
                None
            } else {
                Some(NormLine {
                    text,
                    line: Some(block.open_line + idx),
                })
            }
        })
        .collect()
}

/// Rewrite firmware-relative Slint import paths to the rig's path.
///
/// This is the one *generic* normalisation: the inline macro resolves
/// imports relative to the invoking file, so firmware's
/// `"../theme.slint"` and the rig's `"../../firmware/src/ui/theme.slint"`
/// necessarily name the same file from different places.
fn rewrite_import_paths(lines: &mut [NormLine]) {
    let re = Regex::new(r#"^(import \{ .* \} from )"\.\./([A-Za-z0-9_]+\.slint)"(;)$"#).unwrap();
    for line in lines {
        if let Some(caps) = re.captures(&line.text) {
            let prefix = caps.get(1).unwrap().as_str();
            let file = caps.get(2).unwrap().as_str();
            let suffix = caps.get(3).unwrap().as_str();
            line.text = format!("{prefix}\"../../firmware/src/ui/{file}\"{suffix}");
        }
    }
}

/// Apply one allow-listed substitution. Returns `Err(message)` if the
/// firmware sequence is absent or ambiguous — a stale exemption must fail
/// loudly rather than silently stop covering anything.
fn apply_substitution(lines: &mut Vec<NormLine>, sub: &Substitution) -> Result<(), String> {
    if sub.firmware.is_empty() {
        return Err("substitution has an empty firmware pattern".to_string());
    }
    let mut matches = Vec::new();
    if sub.firmware.len() <= lines.len() {
        for start in 0..=lines.len() - sub.firmware.len() {
            if lines[start..start + sub.firmware.len()]
                .iter()
                .map(|l| l.text.as_str())
                .eq(sub.firmware.iter().copied())
            {
                matches.push(start);
            }
        }
    }
    match matches.as_slice() {
        [] => Err(format!(
            "documented substitution no longer applies (firmware pattern not found): \
             {:?} — reason it existed: {}",
            sub.firmware, sub.why
        )),
        [only] => {
            let start = *only;
            let replacement: Vec<NormLine> = sub
                .rig
                .iter()
                .map(|text| NormLine {
                    text: (*text).to_string(),
                    line: None,
                })
                .collect();
            lines.splice(start..start + sub.firmware.len(), replacement);
            Ok(())
        }
        _ => Err(format!(
            "documented substitution is ambiguous ({} matches): {:?} — reason it \
             existed: {}",
            matches.len(),
            sub.firmware,
            sub.why
        )),
    }
}

fn show(lines: &[NormLine], idx: usize) -> String {
    match lines.get(idx) {
        Some(l) => match l.line {
            Some(line) => format!("line {line}: `{}`", l.text),
            None => format!("(allow-listed substitution) `{}`", l.text),
        },
        None => "<end of block>".to_string(),
    }
}

/// Join normalised lines into one space-separated character stream while
/// recording each line's starting character offset. Comparing this stream
/// (rather than whole lines) means a pure reflow — the same markup wrapped
/// differently in the rig — is correctly treated as whitespace, while any
/// real token change still differs.
fn join_lines(lines: &[NormLine]) -> (Vec<char>, Vec<usize>) {
    let mut chars = Vec::new();
    let mut starts = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            chars.push(' ');
        }
        starts.push(chars.len());
        chars.extend(line.text.chars());
    }
    (chars, starts)
}

/// Index of the normalised line containing character offset `pos`.
fn line_at(starts: &[usize], pos: usize) -> usize {
    if starts.is_empty() {
        return 0;
    }
    starts.partition_point(|&s| s <= pos).saturating_sub(1)
}

/// Compare one screen/rig block pair. Returns at most one violation (the
/// first drift found), because a single misplaced/removed block cascades
/// into a page of line noise — the first differing region is what an
/// operator needs and what this guard's contract promises.
fn compare_pair(
    screen_label: &str,
    screen_src: &str,
    rig_label: &str,
    rig_src: &str,
    substitutions: &[&Substitution],
) -> Vec<Violation> {
    let screen_blocks = extract_blocks(screen_src);
    let rig_blocks = extract_blocks(rig_src);
    if screen_blocks.len() != 1 || rig_blocks.len() != 1 {
        return vec![Violation {
            detail: format!(
                "{screen_label} vs {rig_label}: expected exactly one `slint!{{}}` block in \
                 each file, found {} in the screen and {} in the rig — this guard's \
                 one-block-per-pair mapping no longer describes these files; add an explicit \
                 mapping or allow-list entry rather than guessing.",
                screen_blocks.len(),
                rig_blocks.len()
            ),
        }];
    }

    let mut screen_lines = normalize(&screen_blocks[0]);
    let rig_lines = normalize(&rig_blocks[0]);
    rewrite_import_paths(&mut screen_lines);

    for sub in substitutions {
        if let Err(e) = apply_substitution(&mut screen_lines, sub) {
            return vec![Violation {
                detail: format!("{screen_label} vs {rig_label}: {e}"),
            }];
        }
    }

    let (screen_joined, screen_starts) = join_lines(&screen_lines);
    let (rig_joined, rig_starts) = join_lines(&rig_lines);

    let common = screen_joined.len().min(rig_joined.len());
    let first_diff = (0..common).find(|&i| screen_joined[i] != rig_joined[i]);
    let diff_pos = match first_diff {
        Some(i) => i,
        None if screen_joined.len() == rig_joined.len() => return Vec::new(),
        None => common,
    };
    let screen_idx = line_at(&screen_starts, diff_pos);
    let rig_idx = line_at(&rig_starts, diff_pos);

    let context_start = screen_idx.saturating_sub(2);
    let mut detail = format!(
        "{screen_label} vs {rig_label}: markup drift at the first differing region\n  \
         firmware: {}\n  rig:      {}",
        show(&screen_lines, screen_idx),
        show(&rig_lines, rig_idx),
    );
    for i in context_start..screen_idx {
        detail.push_str(&format!(
            "\n  context:  firmware {} | rig {}",
            screen_lines
                .get(i)
                .map(|l| l.text.as_str())
                .unwrap_or("<end>"),
            rig_lines.get(i).map(|l| l.text.as_str()).unwrap_or("<end>"),
        ));
    }
    if screen_lines.len() != rig_lines.len() {
        detail.push_str(&format!(
            "\n  (block lengths differ: firmware has {} meaningful line(s), rig has {})",
            screen_lines.len(),
            rig_lines.len()
        ));
    }
    detail.push_str(
        "\n  firmware is the source of truth: re-copy the changed markup from the \
         firmware screen into the rig (or add a documented, exact substitution if the \
         difference is legitimately host-only).",
    );
    vec![Violation { detail }]
}

/// Run the full drift guard. Empty vec == every bound rig matches its
/// firmware screen under the documented substitutions.
pub fn check(repo_root: &Path) -> Vec<Violation> {
    let screens_dir = repo_root.join(SCREENS_DIR);
    let mut screens: Vec<PathBuf> = fs::read_dir(&screens_dir)
        .unwrap_or_else(|e| panic!("reading {}: {e}", screens_dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "rs"))
        .filter(|p| p.file_name().and_then(|n| n.to_str()) != Some("mod.rs"))
        .collect();
    screens.sort();

    let mut violations = Vec::new();
    let mut seen_screens = Vec::new();
    for path in &screens {
        let file_name = path.file_name().unwrap().to_string_lossy().to_string();
        seen_screens.push(file_name.clone());
        let bound = BINDINGS.iter().any(|b| b.screen == file_name);
        let allow_listed = NO_FULL_COPY_RIG.iter().any(|(f, _)| *f == file_name);
        match (bound, allow_listed) {
            (true, true) => violations.push(Violation {
                detail: format!(
                    "{SCREENS_DIR}/{file_name} is both bound to a full-copy rig and listed in \
                     NO_FULL_COPY_RIG — remove one."
                ),
            }),
            (false, false) => violations.push(Violation {
                detail: format!(
                    "{SCREENS_DIR}/{file_name} has a `slint!{{}}` block (or may gain one) but is \
                     neither bound to a ui_sim full-copy rig nor listed in NO_FULL_COPY_RIG. A \
                     screen with no drift check is exactly the gap this guard exists to close: \
                     add a `Binding` (and a rig) or an explicit, commented allow-list entry."
                ),
            }),
            _ => {}
        }
    }
    for (allowed, why) in NO_FULL_COPY_RIG {
        if !seen_screens.iter().any(|s| s == allowed) {
            violations.push(Violation {
                detail: format!(
                    "NO_FULL_COPY_RIG contains {allowed}, which no longer exists in \
                     {SCREENS_DIR} — remove the stale allow-list entry (reason it existed: \
                     {why})."
                ),
            });
        }
    }

    for binding in BINDINGS {
        let screen_path = screens_dir.join(binding.screen);
        let rig_path = repo_root.join("ui_sim/src").join(binding.rig);
        let screen_label = format!("{SCREENS_DIR}/{}", binding.screen);
        let rig_label = format!("ui_sim/src/{}", binding.rig);

        let screen_src = match fs::read_to_string(&screen_path) {
            Ok(s) => s,
            Err(e) => {
                violations.push(Violation {
                    detail: format!("{screen_label}: cannot read: {e}"),
                });
                continue;
            }
        };
        let rig_src = match fs::read_to_string(&rig_path) {
            Ok(s) => s,
            Err(e) => {
                violations.push(Violation {
                    detail: format!("{rig_label}: cannot read: {e}"),
                });
                continue;
            }
        };
        violations.extend(compare_pair(
            &screen_label,
            &screen_src,
            &rig_label,
            &rig_src,
            binding.substitutions,
        ));
    }

    violations
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bound_rig_matches_its_firmware_screen() {
        let violations = check(&crate::repo_root_from_manifest_dir());
        assert!(
            violations.is_empty(),
            "\nscreen-markup drift guard found {} violation(s):\n{}\n",
            violations.len(),
            violations
                .iter()
                .map(|v| format!("  - {v}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    fn slint_src(block: &str) -> String {
        format!("fn keep() {{}}\nslint::slint! {{\n{block}\n}}\nfn other() {{}}\n")
    }

    #[test]
    fn identical_blocks_pass_after_comment_and_whitespace_normalisation() {
        let fw = slint_src(
            "    export component Ui inherits Window {\n        // a comment\n        width: 320px;\n        Text { text: \"a b\"; }\n    }",
        );
        let rig = slint_src(
            "export component Ui inherits Window {\n\n    /* block\n       comment */\n    width: 320px;\n    Text {\n        text: \"a b\";\n    }\n}",
        );
        let violations = compare_pair("a.rs", &fw, "b.rs", &rig, &[]);
        assert!(violations.is_empty(), "{violations:?}");
    }

    #[test]
    fn import_path_rewrite_is_applied() {
        let fw = slint_src(
            "import { Theme } from \"../theme.slint\";\nexport component Ui inherits Window { width: 320px; }",
        );
        let rig = slint_src(
            "import { Theme } from \"../../firmware/src/ui/theme.slint\";\nexport component Ui inherits Window { width: 320px; }",
        );
        let violations = compare_pair("a.rs", &fw, "b.rs", &rig, &[]);
        assert!(violations.is_empty(), "{violations:?}");
    }

    #[test]
    fn drift_is_reported_with_both_files_and_the_first_differing_line() {
        let fw = slint_src(
            "export component Ui inherits Window {\n    width: 320px;\n    height: 240px;\n}",
        );
        let rig = slint_src(
            "export component Ui inherits Window {\n    width: 320px;\n    height: 200px;\n}",
        );
        let violations = compare_pair("screen.rs", &fw, "rig.rs", &rig, &[]);
        assert_eq!(violations.len(), 1);
        let detail = &violations[0].detail;
        assert!(detail.contains("screen.rs"), "{detail}");
        assert!(detail.contains("rig.rs"), "{detail}");
        assert!(detail.contains("height: 240px"), "{detail}");
        assert!(detail.contains("height: 200px"), "{detail}");
    }

    #[test]
    fn stale_substitution_fails_loudly() {
        let fw = slint_src("export component Ui inherits Window { width: 320px; }");
        let rig = slint_src("export component Ui inherits Window { width: 320px; }");
        let sub = Substitution {
            why: "test-only",
            firmware: &["this line no longer exists;"],
            rig: &[],
        };
        let violations = compare_pair("a.rs", &fw, "b.rs", &rig, &[&sub]);
        assert_eq!(violations.len(), 1);
        assert!(
            violations[0]
                .detail
                .contains("documented substitution no longer applies"),
            "{}",
            violations[0].detail
        );
    }

    #[test]
    fn missing_rig_block_fails_loudly() {
        let fw = slint_src("export component Ui inherits Window { width: 320px; }");
        let rig = "fn no_markup_here() {}\n";
        let violations = compare_pair("a.rs", &fw, "b.rs", rig, &[]);
        assert_eq!(violations.len(), 1);
        assert!(
            violations[0].detail.contains("expected exactly one"),
            "{}",
            violations[0].detail
        );
    }

    #[test]
    fn comment_only_slint_mention_is_not_a_block() {
        let fw = "// slint::slint! { not a real block }\nfn f() {}\n";
        assert!(extract_blocks(fw).is_empty());
    }

    #[test]
    fn string_literal_slint_mention_is_not_a_block() {
        let fw = "fn f() { let _ = \"slint::slint! { not a block }\"; }\n";
        assert!(extract_blocks(fw).is_empty());
    }
}
