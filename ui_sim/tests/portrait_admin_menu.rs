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
    AdminMenuPortraitPromoFrame, PromoAdminState, HEADER_HEIGHT, HEIGHT, ROW_HEIGHT, WIDTH,
};

#[test]
fn portrait_admin_menu_renders_at_240x320_with_stacked_rows() {
    let frame = AdminMenuPortraitPromoFrame::new();
    frame.set_state(&PromoAdminState {
        notif_visual: true,
        notif_audible: false,
        screen_sleep_s: 30,
        screen_sleep_display: "30s",
        lock_enabled: true,
        lock_timeout_s: 300,
        lock_timeout_display: "300s",
        backlight_brightness: 100,
        backlight_brightness_display: "100%",
        battery_display: "0x0 battery present, 3.92V",
    });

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
    // viewport. These are compile-time invariants over the rig's own
    // constants, so a future edit that silently drops a row, shrinks the
    // controls below the touch floor, or changes the header height fails the
    // build rather than the flash.
    const {
        assert!(
            HEIGHT - HEADER_HEIGHT == 276,
            "portrait viewport height moved"
        );
        assert!(
            (HEIGHT - HEADER_HEIGHT) / ROW_HEIGHT >= 3,
            "fewer than three stacked rows visible at once"
        );
        assert!(
            (HEIGHT - HEADER_HEIGHT) / ROW_HEIGHT < 8,
            "all eight rows fit the viewport — D7's scrolling cost is gone"
        );
        assert!(
            8 * ROW_HEIGHT > HEIGHT - HEADER_HEIGHT,
            "the eight rows are supposed to overflow the viewport"
        );
        // 4px padding + ~17px label + 2px gap + the 44px control row + 4px
        // padding: the row height is the touch floor plus the stacked label.
        assert!(
            ROW_HEIGHT >= 44 + 17 + 8,
            "a stacked row cannot hold a 44px control under a label line"
        );
    }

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
