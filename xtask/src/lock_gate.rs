// SPDX-License-Identifier: GPL-3.0-only
//! Host-run structural guard for the screen-lock overlay's input-gate
//! invariant (`meshcadet-lock-firmware-ui`, screen-lock plan D3):
//! `UiRuntime::step()`'s keyboard and trackball blocks must check
//! `self.locked` BEFORE the branch that reads `self.active_screen`
//! directly, bypassing Slint's own window-component routing.
//!
//! # Why touch is not scanned here
//!
//! Touch's `self.window.dispatch_touch(ev)` reaches whatever component is
//! CURRENTLY attached to the one shared `MinimalSoftwareWindow`
//! (`platform.rs`'s module doc: "the window's currently-set component" is
//! singular). That is only the lock overlay while `locked` if nothing has
//! stolen the window. `trip_lock`'s `screen.show()` does NOT re-attach a
//! retained component, and this scanner originally assumed the overlay was
//! current "by construction" — the phantom-lock bug that assumption hid.
//! Two classes of code can construct a component (Slint's `set_component()`
//! runs in every `::new()` and steals the window):
//!
//! 1. INPUT paths — the keyboard and trackball blocks branch on
//!    `self.active_screen` directly in Rust (`ActiveScreen::MessageView`/
//!    `ActiveScreen::Compose` for keyboard; `handle_trackball_event` for
//!    trackball), bypassing Slint's routing entirely, so they carry an
//!    explicit `self.locked` gate.
//! 2. NON-INPUT dispatch — the boot-splash dismissal gate, the
//!    `pending_nav` drain, and the deferred post-send navigation. These used
//!    to run unconditionally while locked, so a splash dismissal could
//!    construct ContactList over the overlay. They now share the same gate
//!    (`may_construct_screen(self.locked)`); this scanner pins all three
//!    before their first risky construction call, plus the two input gates.
//!
//! Touch itself needs no extra `self.locked` branch once those dispatch
//! paths are gated: the overlay stays the window's current component for the
//! whole locked interval.
//!
//! # What this pins
//!
//! Within each of the keyboard/trackball sections of `step()` (sliced by
//! that section's own `// ── Poll ... ──` header comment, found in the RAW
//! source since `tokenize()` blanks comments to spaces and cannot itself
//! anchor a search), the block must contain `self.locked` (or `!self.locked`
//! — a plain substring match) BEFORE the modality's own risky call —
//! `ActiveScreen::MessageView` for keyboard, `self.handle_trackball_event(`
//! for trackball — in the MASKED (comment/string-blanked) text, so a mere
//! comment mentioning `self.locked` can never satisfy this check.
//!
//! This is a structural scan, not a full data-flow analysis — same
//! "textual precedes" proxy `room_session_erase.rs`'s epoch-ordering check
//! already uses for an analogous ordering invariant, and the same
//! "parse gap = NO-GO, never a silent pass" discipline every scanner in
//! this crate follows.

use std::fs;
use std::path::Path;

pub const UI_MOD_REL_PATH: &str = "firmware/src/ui/mod.rs";

/// Section-header anchors, found in RAW source (see module doc for why).
const KEYBOARD_ANCHOR: &str = "// ── Poll physical keyboard";
const TRACKBALL_ANCHOR: &str = "// ── Poll trackball";
/// End boundary for the trackball block — the next section after it.
const TRACKBALL_END_ANCHOR: &str = "// ── Screen-sleep inactivity check";

/// Non-input dispatch section anchors (raw source, same reason as above).
const SPLASH_ANCHOR: &str = "// ── Boot-splash dismissal gate";
const NAV_ANCHOR: &str = "// ── Process pending navigation requests";
const NAV_END_ANCHOR: &str = "// ── Deferred post-send navigation";
const DEFERRED_END_ANCHOR: &str = "// ── Process a pending lock-unlock attempt";

/// The call each block must not reach without `LOCK_GATE` preceding it.
const KEYBOARD_RISKY_CALL: &str = "ActiveScreen::MessageView";
const TRACKBALL_RISKY_CALL: &str = "self.handle_trackball_event(";
const SPLASH_RISKY_CALL: &str = "self.dismiss_splash(";
const NAV_RISKY_CALL: &str = "self.navigate_to_pin_entry(";
const DEFERRED_RISKY_CALL: &str = "self.navigate_to_message_view(";

/// The gate every block must contain, textually BEFORE its risky call.
const LOCK_GATE: &str = "self.locked";

/// Find exactly one occurrence of `needle` in `haystack`. Returns `Err` on
/// zero or more-than-one hits — ambiguity is a scanner-needs-updating
/// condition, never a guess (same discipline every other xtask scanner
/// uses).
fn find_once(haystack: &str, needle: &str) -> Result<usize, String> {
    let mut it = haystack.match_indices(needle);
    match (it.next(), it.next()) {
        (None, _) => Err(format!(
            "{UI_MOD_REL_PATH}: anchor `{needle}` not found — the section was renamed/removed, \
             or this scanner needs updating"
        )),
        (Some(_), Some(_)) => Err(format!(
            "{UI_MOD_REL_PATH}: anchor `{needle}` occurs more than once — this scanner cannot \
             tell which is the real section header"
        )),
        (Some((i, _)), None) => Ok(i),
    }
}

/// Check one block (already sliced from RAW source) for the gate-precedes-
/// risky-call invariant. `label` names the modality for the violation text.
fn check_block(raw_block: &str, risky_call: &str, label: &str, violations: &mut Vec<String>) {
    let masked = crate::tokenize(raw_block).masked;
    let risky_idx = masked.find(risky_call);
    let gate_idx = masked.find(LOCK_GATE);
    match (gate_idx, risky_idx) {
        (_, None) => violations.push(format!(
            "{UI_MOD_REL_PATH}: the {label} block no longer contains `{risky_call}` — this \
             scanner needs updating"
        )),
        (None, Some(_)) => violations.push(format!(
            "{UI_MOD_REL_PATH}: the {label} block calls `{risky_call}` (reads \
             `self.active_screen` directly, bypassing Slint's window-component routing) with no \
             `{LOCK_GATE}` check anywhere in the block — an input event received while locked \
             could mutate or navigate the retained (hidden) screen, violating D3"
        )),
        (Some(g), Some(r)) if g > r => violations.push(format!(
            "{UI_MOD_REL_PATH}: the {label} block checks `{LOCK_GATE}` AFTER `{risky_call}` \
             instead of before — a gate checked once the active-screen branch already ran cannot \
             prevent it"
        )),
        _ => {}
    }
}

/// Same gate-precedes-risky-call check for a NON-INPUT dispatch block.
/// Separate wording from [`check_block`] because the hazard is construction
/// (Slint's `set_component()` in every `::new()`), not reading a retained
/// screen's state.
fn check_dispatch_gate(
    raw_block: &str,
    risky_call: &str,
    label: &str,
    violations: &mut Vec<String>,
) {
    let masked = crate::tokenize(raw_block).masked;
    let risky_idx = masked.find(risky_call);
    let gate_idx = masked.find(LOCK_GATE);
    match (gate_idx, risky_idx) {
        (_, None) => violations.push(format!(
            "{UI_MOD_REL_PATH}: the {label} block no longer contains `{risky_call}` — this \
             scanner needs updating"
        )),
        (None, Some(_)) => violations.push(format!(
            "{UI_MOD_REL_PATH}: the {label} block can reach `{risky_call}` with no \
             `{LOCK_GATE}` gate anywhere in the block — a non-input dispatch while locked can \
             construct a screen over the lock overlay, desynchronising `locked` from what is \
             drawn and pinning the panel to the lock's frame"
        )),
        (Some(g), Some(r)) if g > r => violations.push(format!(
            "{UI_MOD_REL_PATH}: the {label} block checks `{LOCK_GATE}` AFTER `{risky_call}` \
             instead of before — the screen has already been constructed over the overlay"
        )),
        _ => {}
    }
}

/// Scan already-read `firmware/src/ui/mod.rs` source and return every
/// violation of the lock-gate invariant. Empty vec == the contract holds.
pub fn check_source(ui_mod_src: &str) -> Vec<String> {
    let mut violations = Vec::new();

    // ── Non-input dispatch: cannot construct over the overlay ────────────
    let splash_off = match find_once(ui_mod_src, SPLASH_ANCHOR) {
        Ok(v) => v,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };
    let nav_off = match find_once(ui_mod_src, NAV_ANCHOR) {
        Ok(v) => v,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };
    let nav_end_off = match find_once(ui_mod_src, NAV_END_ANCHOR) {
        Ok(v) => v,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };
    let deferred_end_off = match find_once(ui_mod_src, DEFERRED_END_ANCHOR) {
        Ok(v) => v,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };
    if !(splash_off < nav_off && nav_off < nav_end_off && nav_end_off < deferred_end_off) {
        violations.push(format!(
            "{UI_MOD_REL_PATH}: expected dispatch anchor order splash < pending-nav < \
             deferred-nav < lock-unlock block (got byte offsets \
             {splash_off}/{nav_off}/{nav_end_off}/{deferred_end_off}) — step()'s section \
             ordering changed; this scanner needs updating"
        ));
        return violations;
    }
    check_dispatch_gate(
        &ui_mod_src[splash_off..nav_off],
        SPLASH_RISKY_CALL,
        "splash-dismissal",
        &mut violations,
    );
    check_dispatch_gate(
        &ui_mod_src[nav_off..nav_end_off],
        NAV_RISKY_CALL,
        "pending-navigation",
        &mut violations,
    );
    check_dispatch_gate(
        &ui_mod_src[nav_end_off..deferred_end_off],
        DEFERRED_RISKY_CALL,
        "deferred post-send navigation",
        &mut violations,
    );

    // ── Input paths: explicit `self.locked` gate ─────────────────────────
    let keyboard_off = match find_once(ui_mod_src, KEYBOARD_ANCHOR) {
        Ok(v) => v,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };
    let trackball_off = match find_once(ui_mod_src, TRACKBALL_ANCHOR) {
        Ok(v) => v,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };
    let trackball_end_off = match find_once(ui_mod_src, TRACKBALL_END_ANCHOR) {
        Ok(v) => v,
        Err(e) => {
            violations.push(e);
            return violations;
        }
    };
    if !(keyboard_off < trackball_off && trackball_off < trackball_end_off) {
        violations.push(format!(
            "{UI_MOD_REL_PATH}: expected anchor order keyboard < trackball < screen-sleep-check \
             (got byte offsets {keyboard_off}/{trackball_off}/{trackball_end_off}) — step()'s \
             section ordering changed; this scanner needs updating"
        ));
        return violations;
    }

    let keyboard_block = &ui_mod_src[keyboard_off..trackball_off];
    let trackball_block = &ui_mod_src[trackball_off..trackball_end_off];

    check_block(
        keyboard_block,
        KEYBOARD_RISKY_CALL,
        "keyboard",
        &mut violations,
    );
    check_block(
        trackball_block,
        TRACKBALL_RISKY_CALL,
        "trackball",
        &mut violations,
    );

    violations
}

/// Read [`UI_MOD_REL_PATH`] under `repo_root` and return every violation.
pub fn check(repo_root: &Path) -> Vec<String> {
    let path = repo_root.join(UI_MOD_REL_PATH);
    match fs::read_to_string(&path) {
        Ok(src) => check_source(&src),
        Err(e) => vec![format!("reading {}: {e}", path.display())],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The actual guard: the shipped `firmware/src/ui/mod.rs` gates both
    /// the keyboard and trackball blocks on `self.locked` before their
    /// respective active-screen-dependent risky call.
    #[test]
    fn lock_gate_contract_holds() {
        let violations = check(&crate::repo_root_from_manifest_dir());
        assert!(
            violations.is_empty(),
            "screen-lock input-gate contract violated:\n  - {}",
            violations.join("\n  - ")
        );
    }

    /// Minimal synthetic stand-in for `step()`'s three relevant sections,
    /// close enough in shape to exercise this scanner without depending on
    /// the real (large, frequently-edited) file.
    fn synthetic_step(keyboard_gated: bool, trackball_gated: bool) -> String {
        synthetic_step_with_dispatch(true, true, true, keyboard_gated, trackball_gated)
    }

    fn synthetic_step_with_dispatch(
        splash_gated: bool,
        nav_gated: bool,
        deferred_gated: bool,
        keyboard_gated: bool,
        trackball_gated: bool,
    ) -> String {
        let splash_gate = if splash_gated {
            "&& may_construct_screen(self.locked)"
        } else {
            ""
        };
        let nav_gate = if nav_gated {
            "if may_construct_screen(self.locked) {"
        } else {
            "if true {"
        };
        let deferred_gate = if deferred_gated {
            "if may_construct_screen(self.locked) && elapsed {"
        } else {
            "if elapsed {"
        };
        let keyboard_body = if keyboard_gated {
            r#"
            if self.locked {
                // no-op while locked
            } else {
                let compose_seed = if matches!(self.active_screen, ActiveScreen::MessageView(_)) {
                    message_view_compose_seed(byte)
                } else {
                    None
                };
            }
            "#
        } else {
            r#"
            let compose_seed = if matches!(self.active_screen, ActiveScreen::MessageView(_)) {
                message_view_compose_seed(byte)
            } else {
                None
            };
            "#
        };
        let trackball_body = if trackball_gated {
            "if !self.locked { self.handle_trackball_event(ev); }"
        } else {
            "self.handle_trackball_event(ev);"
        };
        format!(
            r#"
            // ── Boot-splash dismissal gate ──────────────────────────────
            if !self.splash_dismiss_attempted {splash_gate} && is_splash {{
                self.dismiss_splash();
            }}

            // ── Process pending navigation requests ─────────────────────
            let nav = self.pending_nav.get();
            if nav != 0 {{
                self.pending_nav.set(0);
                {nav_gate}
                    self.navigate_to_pin_entry();
                }}
            }}

            // ── Deferred post-send navigation ───────────────────────────
            {deferred_gate}
                self.navigate_to_message_view(hash, false);
            }}

            // ── Process a pending lock-unlock attempt ───────────────────
            if pending {{ }}

            // ── Poll physical keyboard ──────────────────────────────────
            {{
                {keyboard_body}
            }}

            // ── Poll trackball ──────────────────────────────────────────
            if let Some(ref mut tb) = self.trackball {{
                {trackball_body}
            }}

            // ── Screen-sleep inactivity check ───────────────────────────
            if !self.screen_asleep {{ }}
            "#
        )
    }

    #[test]
    fn synthetic_baseline_both_gated_is_clean() {
        assert_eq!(
            check_source(&synthetic_step(true, true)),
            Vec::<String>::new()
        );
    }

    /// The mutation this guard exists for: the keyboard block loses its
    /// `self.locked` gate, so a printable key typed while locked would
    /// reach the (retained, hidden) MessageView/Compose active-screen
    /// branches directly.
    #[test]
    fn ungated_keyboard_block_is_caught() {
        let violations = check_source(&synthetic_step(false, true));
        assert!(
            violations
                .iter()
                .any(|v| v.contains("keyboard block calls")),
            "expected a keyboard violation, got {violations:?}"
        );
        assert!(
            !violations
                .iter()
                .any(|v| v.contains("trackball block calls")),
            "trackball is still gated and must not be flagged, got {violations:?}"
        );
    }

    /// The other half: the trackball block loses its gate.
    #[test]
    fn ungated_trackball_block_is_caught() {
        let violations = check_source(&synthetic_step(true, false));
        assert!(
            violations
                .iter()
                .any(|v| v.contains("trackball block calls")),
            "expected a trackball violation, got {violations:?}"
        );
    }

    /// Ordering matters, not mere presence: a `self.locked` check that
    /// exists in the block but AFTER the risky call already ran is exactly
    /// as ineffective as no gate at all.
    #[test]
    fn gate_present_but_after_the_risky_call_is_caught() {
        let src = synthetic_step(true, true).replace(
            "if !self.locked { self.handle_trackball_event(ev); }",
            "self.handle_trackball_event(ev); if !self.locked { }",
        );
        let violations = check_source(&src);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("trackball") && v.contains("AFTER")),
            "expected an ordering violation, got {violations:?}"
        );
    }

    /// A comment merely MENTIONING `self.locked` inside the block, with no
    /// real code gate, must not satisfy the check — tokenize() blanks
    /// comment bodies before the keyword search runs.
    #[test]
    fn comment_only_mention_does_not_satisfy_the_gate() {
        let src = synthetic_step(false, true).replace(
            "let compose_seed",
            "// self.locked is handled elsewhere, trust me\n                let compose_seed",
        );
        let violations = check_source(&src);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("keyboard block calls")),
            "a comment-only mention must not satisfy the gate; got {violations:?}"
        );
    }

    /// The phantom-lock regression: the splash gate loses its lock gate and
    /// a boot-locked splash dismissal can construct ContactList over the
    /// overlay.
    #[test]
    fn ungated_splash_dismissal_is_caught() {
        let violations = check_source(&synthetic_step_with_dispatch(false, true, true, true, true));
        assert!(
            violations
                .iter()
                .any(|v| v.contains("splash-dismissal") && v.contains("dismiss_splash")),
            "expected a splash-dismissal violation, got {violations:?}"
        );
    }

    /// The same regression through `pending_nav`: a queued navigation
    /// constructs a screen over the lock overlay.
    #[test]
    fn ungated_pending_navigation_is_caught() {
        let violations = check_source(&synthetic_step_with_dispatch(true, false, true, true, true));
        assert!(
            violations
                .iter()
                .any(|v| v.contains("pending-navigation") && v.contains("navigate_to_pin_entry")),
            "expected a pending-navigation violation, got {violations:?}"
        );
    }

    /// And through the deferred post-send navigation.
    #[test]
    fn ungated_deferred_navigation_is_caught() {
        let violations = check_source(&synthetic_step_with_dispatch(true, true, false, true, true));
        assert!(
            violations
                .iter()
                .any(|v| v.contains("deferred post-send navigation")
                    && v.contains("navigate_to_message_view")),
            "expected a deferred-navigation violation, got {violations:?}"
        );
    }

    /// Parse gaps fail loud rather than passing silently.
    #[test]
    fn missing_anchor_is_a_violation_not_a_silent_pass() {
        let violations = check_source("fn step(&mut self) {}");
        assert!(
            violations
                .iter()
                .any(|v| v.contains("anchor") && v.contains("not found")),
            "expected a missing-anchor violation, got {violations:?}"
        );
    }
}
