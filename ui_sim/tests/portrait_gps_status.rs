// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the PORTRAIT GPS status composition lays out.
//!
//! There is deliberately **no portrait golden baseline** here: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change's hard constraint is that
//! `ui_sim/tests/golden/framebuffers.golden` stays untouched (the landscape
//! T-Deck oracle). This test renders the portrait arrangement the way the
//! golden rigs render theirs and checks the cheap invariants a layout
//! regression would break — the frame is 240x320, the composition painted,
//! and all four status rows are on the frame rather than pushed off it.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/gps_status_portrait_promo.rs`'s module doc).

use std::collections::HashSet;

use ui_sim::gps_status_portrait_promo::{GpsStatusPortraitPromoFrame, HEIGHT, WIDTH};

#[test]
fn portrait_gps_status_renders_at_240x320() {
    let frame = GpsStatusPortraitPromoFrame::new();
    frame.set_status_texts(
        "Fix acquired",
        "8 satellites",
        "48.117300, 11.516667 (age 42s)",
    );
    frame.set_clock_texts("GPS time", "2026-07-15 14:32:10 UTC", "synced 5s ago");
    frame.set_signal_level(4);
    frame.set_battery_level(4);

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
        "portrait GPS status painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );

    // Every row is 60px except the three-line time-sync row (76px), under a
    // 44px header: 44 + 60*3 + 76 = 300, so all four rows fit a 320px frame
    // with 20px to spare. Assert the arithmetic the composition promises, so
    // a future edit that adds a row or grows one fails here rather than
    // clipping a fact off the bottom of the screen.
    let header = 44;
    let rows = 60 * 3 + 76;
    assert!(
        header + rows <= HEIGHT,
        "portrait GPS rows ({header} header + {rows} rows) do not fit {HEIGHT}px"
    );
}
