// SPDX-License-Identifier: GPL-3.0-only
//! Compose screen — pure shortcode-prefix scan for the `:shortcode:` emoji
//! autocomplete, the Return-to-send guard, the post-send navigation deferral
//! timing, and the on-screen-keyboard payload classifier (ADR-0016 D6: the
//! Heltec's touch keys must reach the physical keyboard's editing semantics,
//! so their payloads are classified here and routed through the same
//! `dispatch_key` path the physical bytes use).
//!
//! The `slint::slint!{}` view and the `ComposeScreen` Rust wrapper stay in
//! `firmware/src/ui/screens/compose.rs` (they depend on Slint); only the
//! plain-data helpers below move here so their tests execute under `cargo
//! test --workspace` (this crate is a detached, cross-compiled workspace —
//! see `Cargo.toml`'s doc comment — so a `#[cfg(test)]` block written there
//! would type-check but never run). See
//! `docs/adr/0005-firmware-core-extraction.md`.

/// Return the in-progress `:shortcode` token: the text after the last `:` in
/// `text`, provided that tail contains only shortcode characters (ASCII
/// alphanumerics and `_`).  An empty tail (a just-typed trailing `:`) is a
/// valid prefix and matches every shortcode.  Returns `None` when there is no
/// `:` or when the tail has already been terminated (e.g. by whitespace or a
/// closing `:`), so the autocomplete bar is hidden outside shortcode entry.
pub fn current_shortcode_prefix(text: &str) -> Option<&str> {
    let colon = text.rfind(':')?;
    let tail = &text[colon + 1..];
    if tail.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Some(tail)
    } else {
        None
    }
}

/// Decide whether a Return keypress in the Compose draft should trigger Send.
///
/// Returns `true` whenever `draft` has non-whitespace content — the same
/// intent as the Send button, which sends whatever text is present. Returns
/// `false` for empty or whitespace-only drafts, an explicit guard against
/// empty sends: `UiRuntime::step()` treats a `false` result as a total no-op
/// (no send, no navigation, and — because Return is intercepted before
/// `key_text` dispatch — no newline inserted either), rather than falling
/// back to the button's behavior of silently discarding the draft and still
/// navigating back to MessageView.
///
/// Pure (no Slint/hardware dependency) so this acceptance-critical decision
/// (empty/whitespace must not send) is host-testable in isolation.
pub fn compose_return_should_send(draft: &str) -> bool {
    !draft.trim().is_empty()
}

/// The draft-editing action an on-screen-keyboard payload maps to.
///
/// The Heltec V4 has no physical keyboard, so its on-screen keys must reach
/// the SAME editing semantics the physical T-Deck path already has. Rather
/// than re-implement insertion/deletion in the keyboard component, the OSK's
/// payload is classified here and then routed exactly like a physical byte:
///
/// * [`OskKeyAction::Insert`] — `UiRuntime` dispatches the text as a Slint
///   `KeyPressed`/`KeyReleased` pair (what `keyboard::key_text` produces for
///   a printable byte), so the focused `TextInput` owns caret/selection
///   placement.
/// * [`OskKeyAction::Backspace`] — dispatched as the `Key::Backspace`
///   payload (`"\u{8}"`), which is byte-for-byte the payload
///   `keyboard::key_text(0x08)` returns. Slint's `TextInput` then deletes the
///   selection when there is one and the previous character otherwise
///   (`i-slint-core`'s `TextInput::select_and_delete`).
/// * [`OskKeyAction::Return`] — `UiRuntime`'s intercepted-Return arm, gated
///   by [`compose_return_should_send`] (the physical Return convention).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OskKeyAction<'a> {
    /// Printable text (one character, or a single space).
    Insert(&'a str),
    /// The `Key::Backspace` sentinel — delete the selection, else one char.
    Backspace,
    /// The `Key::Return` sentinel — send the draft.
    Return,
}

/// Classify one on-screen-keyboard payload.
///
/// The two sentinel strings are the same ones `slint::platform::Key::Backspace`
/// and `Key::Return` convert to (`"\u{8}"` and `"\n"`), i.e. what the
/// physical keyboard path already sends through `window.dispatch_key`. The
/// OSK only produces the sentinels from its two dedicated callbacks, so a
/// printable payload can never be mistaken for one of them.
pub fn osk_key_action(payload: &str) -> OskKeyAction<'_> {
    match payload {
        "\u{8}" => OskKeyAction::Backspace,
        "\n" => OskKeyAction::Return,
        text => OskKeyAction::Insert(text),
    }
}

/// Pure predicate: has `UiRuntime::step()`'s deferred post-send Compose →
/// MessageView navigation deadline (`UiRuntime::
/// deferred_message_view_nav_at_ms`) elapsed?
///
/// Extracted from `step()`'s hardware-bound body so this timing edge —
/// unarmed, armed-but-not-yet-due, and armed-and-due (including the exact
/// boundary) — is covered by a host-native unit test independent of the
/// display/touch stack. The deferral itself exists so the Send button's
/// `RocketOnSend` one-shot has time to actually render on the still-live
/// Compose screen before it gets torn down by the screen swap to
/// MessageView.
pub fn send_nav_deferral_elapsed(deferred_at_ms: Option<u64>, now_ms: u64) -> bool {
    matches!(deferred_at_ms, Some(at_ms) if now_ms >= at_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_colon_opens_with_empty_prefix() {
        assert_eq!(current_shortcode_prefix("hello :"), Some(""));
    }

    #[test]
    fn partial_shortcode_is_the_prefix() {
        assert_eq!(current_shortcode_prefix("hi :sm"), Some("sm"));
        assert_eq!(current_shortcode_prefix(":rock"), Some("rock"));
    }

    #[test]
    fn closed_or_absent_shortcode_yields_none() {
        // Closed by whitespace after the token.
        assert_eq!(current_shortcode_prefix(":smile "), None);
        // No colon at all.
        assert_eq!(current_shortcode_prefix("plain text"), None);
        // A completed :shortcode: -> tail after last ':' is empty => Some(""),
        // which is acceptable (re-opens for a new shortcode after the colon).
    }

    // ── compose_return_should_send ────────────────────────────────────────
    //
    // Acceptance-critical: Return sends non-empty drafts; empty/whitespace-only
    // drafts must NOT send (an explicit guard-against-empty-sends requirement).

    #[test]
    fn non_empty_draft_sends_on_return() {
        assert!(compose_return_should_send("hi"));
        assert!(compose_return_should_send("  hi  ")); // surrounding whitespace is fine
        assert!(compose_return_should_send("a"));
        assert!(compose_return_should_send(":smile:"));
    }

    #[test]
    fn empty_or_whitespace_only_draft_does_not_send() {
        assert!(!compose_return_should_send(""));
        assert!(!compose_return_should_send(" "));
        assert!(!compose_return_should_send("   \t  "));
        assert!(!compose_return_should_send("\n"));
    }

    // ── osk_key_action ──────────────────────────────────────────────────────
    //
    // The Heltec's on-screen keyboard must reach the physical keyboard's
    // editing semantics, which starts with producing the SAME payloads. These
    // tests pin the payload strings to `slint::platform::Key`'s own sentinels
    // (firmware's `keyboard::key_text` maps 0x08 and 0x0D to exactly these
    // strings) so a stray `"\u{8}"`/`"\n"` typo cannot silently turn Delete
    // into a printable character.

    #[test]
    fn osk_payloads_classify_to_the_physical_key_actions() {
        // `slint::platform::Key::Backspace` -> "\u{8}", the byte the T-Deck
        // keyboard driver's `key_text(0x08)` returns.
        assert_eq!(osk_key_action("\u{8}"), OskKeyAction::Backspace);
        // `Key::Return` -> "\n", what `key_text(0x0D | 0x0A)` returns.
        assert_eq!(osk_key_action("\n"), OskKeyAction::Return);
        // Printable text, a space, and a shortcode colon are all insertions.
        assert_eq!(osk_key_action("a"), OskKeyAction::Insert("a"));
        assert_eq!(osk_key_action("A"), OskKeyAction::Insert("A"));
        assert_eq!(osk_key_action(" "), OskKeyAction::Insert(" "));
        assert_eq!(osk_key_action(":"), OskKeyAction::Insert(":"));
        // Symbol-layer caps (including quote/backslash keys) survive verbatim.
        assert_eq!(osk_key_action("\\"), OskKeyAction::Insert("\\"));
        assert_eq!(osk_key_action("#"), OskKeyAction::Insert("#"));
    }

    #[test]
    fn osk_sentinels_are_not_reachable_from_a_printable_key() {
        // The OSK's key table is printable ASCII + space; neither control
        // character can be produced by a cap, so `Insert` can never be
        // confused with the two actions above.
        assert!(!'\u{8}'.is_ascii_graphic());
        assert!(!'\n'.is_ascii_graphic());
        for cap in "qwertyuiopasdfghjklzxcvbnm1234567890.,!?'\":;-_()/@#&%*+=$^`{}[]\\|~<> ".chars()
        {
            assert!(
                !matches!(
                    osk_key_action(&cap.to_string()),
                    OskKeyAction::Backspace | OskKeyAction::Return
                ),
                "printable cap {cap:?} classified as a control action",
            );
        }
    }

    // ── send_nav_deferral_elapsed ─────────────────────────────────────────
    //
    // Regression guard: RocketOnSend's one-shot must have its full 400ms window to
    // render on the still-live Compose screen before step() swaps to
    // MessageView.

    #[test]
    fn no_deferral_armed_never_elapses() {
        assert!(!send_nav_deferral_elapsed(None, 0));
        assert!(!send_nav_deferral_elapsed(None, u64::MAX));
    }

    #[test]
    fn deferral_not_yet_elapsed_before_the_deadline() {
        assert!(!send_nav_deferral_elapsed(Some(1_000), 999));
    }

    #[test]
    fn deferral_elapsed_at_and_past_the_deadline() {
        // Exactly-at-deadline counts as elapsed (`>=`), not just strictly past.
        assert!(send_nav_deferral_elapsed(Some(1_000), 1_000));
        assert!(send_nav_deferral_elapsed(Some(1_000), 1_500));
    }
}
