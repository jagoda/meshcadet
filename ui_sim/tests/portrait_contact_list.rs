// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the portrait contact-list composition lays out.
//!
//! There is deliberately **no portrait golden baseline** here: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this task's hard constraint is that `ui_sim/tests/golden/framebuffers.golden`
//! stays untouched. This test therefore renders the portrait arrangement the
//! same way the golden rig renders the landscape one and checks the cheap
//! invariants a layout regression would break — the frame is 240x320 and the
//! composition actually painted content rather than a blank rectangle.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/contact_list_promo.rs`'s module doc).

use std::collections::HashSet;

use ui_sim::contact_list_promo::{
    ContactListPromoFrame, PromoContact, PORTRAIT_HEIGHT, PORTRAIT_WIDTH,
};

#[test]
fn portrait_contact_list_renders_at_240x320() {
    let frame = ContactListPromoFrame::new_portrait();
    frame.set_contacts(&[
        PromoContact {
            name: "Admiral Vega",
            initial: "A",
            preview: "Telemetry nominal, ready for the burn.",
            time_str: "2m",
            unread: 2,
        },
        PromoContact {
            name: "Cadet Orion",
            initial: "C",
            preview: "Course correction accepted.",
            time_str: "9m",
            unread: 0,
        },
        PromoContact {
            name: "Flight Control",
            initial: "F",
            preview: "Window opens in 04:12.",
            time_str: "1h",
            unread: 0,
        },
        PromoContact {
            name: "Deep Space Relay",
            initial: "D",
            preview: "Carrier reacquired, signal steady.",
            time_str: "3h",
            unread: 1,
        },
    ]);

    // The screen's one-shot `content_opacity` fade is 200ms; sleep past it so
    // the assertion sees the settled composition rather than a transparent
    // first frame.
    std::thread::sleep(std::time::Duration::from_millis(250));

    let fb = frame.render();
    assert_eq!(
        fb.len(),
        (PORTRAIT_WIDTH * PORTRAIT_HEIGHT) as usize,
        "portrait frame must render at 240x320"
    );
    assert_eq!((PORTRAIT_WIDTH, PORTRAIT_HEIGHT), (240, 320));

    // A blank/zero-sized composition would be one colour. The real screen
    // has the starfield backdrop, header bands, avatar circles, text and
    // separators, so require a comfortably non-trivial palette.
    let colours: HashSet<u16> = fb.iter().map(|px| px.0).collect();
    assert!(
        colours.len() > 16,
        "portrait contact list painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );
}
