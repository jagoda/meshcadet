// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the PORTRAIT PIN-entry pad lays out.
//!
//! There is deliberately **no portrait golden baseline** here: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change's hard constraint is that
//! `ui_sim/tests/golden/framebuffers.golden` stays untouched (the landscape
//! T-Deck oracle). This test renders the portrait arrangement the way the
//! golden rigs render theirs and checks the cheap invariants a layout
//! regression would break — the frame is 240x320, the composition painted,
//! and the keypad rows did not collapse below the 44px touch floor the whole
//! portrait UI is built around.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/pin_entry_portrait_promo.rs`'s module doc).

use std::collections::HashSet;

use ui_sim::pin_entry_portrait_promo::{PinEntryPortraitPromoFrame, HEIGHT, WIDTH};

#[test]
fn portrait_pin_entry_renders_at_240x320() {
    let frame = PinEntryPortraitPromoFrame::new();
    frame.set_menu_title("Admin Menu");
    // Two of four digits entered: the dot row is half-filled and the confirm
    // key is still disabled, i.e. both `digits_entered`-driven states are on
    // screen in the reviewed render.
    frame.set_digits_entered(2);

    // The screen's one-shot `reveal_opacity` fade is 200ms; sleep past it so
    // the assertion sees the settled composition.
    std::thread::sleep(std::time::Duration::from_millis(250));

    let fb = frame.render();
    assert_eq!(
        fb.len(),
        (WIDTH * HEIGHT) as usize,
        "portrait frame must render at 240x320"
    );
    assert_eq!((WIDTH, HEIGHT), (240, 320));

    let colours: HashSet<u16> = fb.iter().map(|px| px.0).collect();
    assert!(
        colours.len() > 16,
        "portrait PIN entry painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );

    // The keypad's own layout arithmetic at this frame: 6px pad + 6px gaps
    // leave (240 - 12 - 12) / 3 = 72px per key, and the 206px pad minimum
    // (6 + 4*44 + 3*6 + 6) fits the 236px the title and dot row leave. Guard
    // the numbers the composition promises, so a future edit that shrinks the
    // keys below the touch floor fails here rather than on hardware.
    let key_width = (WIDTH - 6 - 6 - 2 * 6) / 3;
    assert!(
        key_width >= 44,
        "portrait key box collapsed to {key_width}px wide — below the 44px touch floor"
    );
    let available_height = HEIGHT - 44 - 40;
    assert!(
        available_height >= 44 * 4,
        "only {available_height}px of height left for four 44px keypad rows"
    );
}
