// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the PORTRAIT message-view composition lays out.
//!
//! There is deliberately **no portrait golden baseline** here: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change's hard constraint is that
//! `ui_sim/tests/golden/framebuffers.golden` stays untouched (the landscape
//! T-Deck oracle). This test therefore renders the portrait arrangement the
//! same way the golden rig renders the landscape one and checks the cheap
//! invariants a layout regression would break — the frame is 240x320 and the
//! composition actually painted content rather than a blank rectangle.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/message_view_portrait_promo.rs`'s module doc).

use std::collections::HashSet;

use ui_sim::message_view_portrait_promo::{
    MessageViewPortraitPromoFrame, PromoMessage, HEIGHT, WIDTH,
};

#[test]
fn portrait_message_view_renders_at_240x320() {
    let frame = MessageViewPortraitPromoFrame::new();
    frame.set_thread(
        "Nova",
        &[
            PromoMessage {
                text: "Just spotted a bright pass overhead - ISS maybe?",
                from_name: "",
                time_str: "2:14p",
                is_ours: false,
                delivery_state: 0,
            },
            PromoMessage {
                text: "Nice catch! Any photos?",
                from_name: "",
                time_str: "2:15p",
                is_ours: true,
                delivery_state: 1,
            },
            PromoMessage {
                text: "Snapped a few - sending later tonight",
                from_name: "",
                time_str: "2:16p",
                is_ours: false,
                delivery_state: 0,
            },
            PromoMessage {
                text: "Can't wait!",
                from_name: "",
                time_str: "2:17p",
                is_ours: true,
                delivery_state: 0,
            },
        ],
    );
    frame.set_signal_level(4);
    frame.set_battery_level(4);

    // The screen's one-shot `content_opacity` fade is 200ms; sleep past it so
    // the assertion sees the settled composition rather than a transparent
    // first frame.
    std::thread::sleep(std::time::Duration::from_millis(250));

    let fb = frame.render();
    assert_eq!(
        fb.len(),
        (WIDTH * HEIGHT) as usize,
        "portrait frame must render at 240x320"
    );
    assert_eq!((WIDTH, HEIGHT), (240, 320));

    // A blank/zero-sized composition would be one colour. The real screen has
    // the starfield backdrop, header band, both bubble fills, text and the
    // Write pill, so require a comfortably non-trivial palette.
    let colours: HashSet<u16> = fb.iter().map(|px| px.0).collect();
    assert!(
        colours.len() > 16,
        "portrait message view painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );
}
