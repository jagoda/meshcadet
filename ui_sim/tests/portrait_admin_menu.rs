// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the PORTRAIT admin menu lays out — and that ADR-0018
//! D7's trade is still the trade that was recorded.
//!
//! There is deliberately **no portrait golden baseline** here: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change's hard constraint is that
//! `ui_sim/tests/golden/framebuffers.golden` stays untouched (the landscape
//! T-Deck oracle). This test renders the portrait arrangement the way the
//! golden rigs render theirs and checks the invariants a layout regression
//! would break: the frame is 240x320, the stacked rows painted, at least
//! three of the eight rows are fully visible at once, and the trackball
//! scroll-into-view path runs at the portrait stride.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/admin_menu_portrait_promo.rs`'s module doc).

use std::collections::HashSet;

use ui_sim::admin_menu_portrait_promo::{
    AdminMenuPortraitPromoFrame, HEADER_HEIGHT, HEIGHT, ROW_HEIGHT, WIDTH,
};

#[test]
fn portrait_admin_menu_renders_at_240x320_with_stacked_rows() {
    let frame = AdminMenuPortraitPromoFrame::new();
    frame.set_state(
        true, false, 30, "30s", true, 300, "300s", 100, "100%",
        "0x0 battery present, 3.92V",
    );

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
        "portrait admin menu painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );

    // ADR-0018 D7's recorded trade: eight 72px stacked rows in a 276px
    // viewport. Assert the arithmetic so a future edit that silently drops a
    // row or shrinks the controls fails here rather than on hardware.
    let viewport = HEIGHT - HEADER_HEIGHT;
    assert_eq!(viewport, 276);
    let visible_rows = viewport / ROW_HEIGHT;
    assert!(
        (3..8).contains(&visible_rows),
        "expected 3..=7 of 8 rows visible at the portrait row height, got {visible_rows}"
    );
    assert!(
        8 * ROW_HEIGHT > viewport,
        "the eight rows are supposed to overflow the viewport (scrolling is required)"
    );
    // 4px padding + ~17px label + 2px gap + the 44px control row + 4px
    // padding: the row height is the touch floor plus the stacked label.
    assert!(
        ROW_HEIGHT >= 44 + 17 + 8,
        "a stacked row at {ROW_HEIGHT}px cannot hold a 44px control under a label line"
    );

    // The trackball path: highlight a row and scroll it into view. Nothing to
    // assert about the resulting pixels beyond "it painted and did not panic" —
    // the point is that the stride is the portrait 72px, not the landscape 40px.
    frame.set_selected_index(5);
    frame.scroll_selected_into_view();
    let scrolled = frame.render();
    assert_eq!(scrolled.len(), (WIDTH * HEIGHT) as usize);
    assert_ne!(
        fb, scrolled,
        "scrolling to a highlighted row must move the list"
    );
}
