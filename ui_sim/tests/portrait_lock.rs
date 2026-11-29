// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the PORTRAIT lock overlay lays out.
//!
//! There is deliberately **no portrait golden baseline** here: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change's hard constraint is that
//! `ui_sim/tests/golden/framebuffers.golden` stays untouched (the landscape
//! T-Deck oracle). This test renders the portrait arrangement the way the
//! golden rigs render theirs and checks the cheap invariants a layout
//! regression would break — the frame is 240x320, the composition painted,
//! and both of the screen's two mutually exclusive states (numpad, backoff
//! countdown) paint at that frame.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/lock_portrait_promo.rs`'s module doc).

use std::collections::HashSet;

use ui_sim::lock_portrait_promo::{LockPortraitPromoFrame, HEIGHT, WIDTH};

fn distinct_colours(fb: &[slint::platform::software_renderer::Rgb565Pixel]) -> usize {
    let colours: HashSet<u16> = fb.iter().map(|px| px.0).collect();
    colours.len()
}

#[test]
fn portrait_lock_renders_at_240x320_in_both_states() {
    let frame = LockPortraitPromoFrame::new();
    // Two waiting messages (the D5 count-only badge) and one digit entered,
    // so the dot row shows both filled and empty dots in the reviewed frame.
    frame.set_unread_count(2);
    frame.set_digits_entered(1);

    // The screen's one-shot `reveal_opacity` fade is 200ms; sleep past it so
    // the assertions see the settled composition.
    std::thread::sleep(std::time::Duration::from_millis(250));

    let fb = frame.render();
    assert_eq!(
        fb.len(),
        (WIDTH * HEIGHT) as usize,
        "portrait frame must render at 240x320"
    );
    assert_eq!((WIDTH, HEIGHT), (240, 320));
    let keypad_colours = distinct_colours(&fb);
    assert!(
        keypad_colours > 16,
        "portrait lock painted only {keypad_colours} distinct colours with the numpad shown — \
         layout likely collapsed"
    );

    // The other state: the escalating lockout replaces the numpad with the
    // countdown panel. It must paint at the same frame (nothing pushed off the
    // 320px panel), and it must be a visibly different composition from the
    // numpad state rather than the pad left half-painted.
    frame.set_backing_off("Try again in 23s");
    let backoff_fb = frame.render();
    assert_eq!(backoff_fb.len(), (WIDTH * HEIGHT) as usize);
    let backoff_colours = distinct_colours(&backoff_fb);
    assert!(
        backoff_colours > 8,
        "portrait lock painted only {backoff_colours} distinct colours in the backoff state — \
         the countdown panel likely collapsed"
    );
    assert_ne!(
        fb, backoff_fb,
        "the backoff state must replace the numpad, not paint on top of it"
    );
}
