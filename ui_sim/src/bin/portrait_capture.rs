// SPDX-License-Identifier: GPL-3.0-only
//! Render ONE portrait (Heltec 240x320) screen composition and write it as a
//! PNG under `docs/renders/portrait-screens/`.
//!
//! These PNGs are the review artifact for ADR-0018's portrait leg: the owner
//! looks at the arrangement before it costs a flash. Each screen is rendered
//! from its real firmware markup (the `ui_sim` rig that
//! `xtask verify-screen-markup-drift` binds to the screen file), at the real
//! 240x320 frame, through the real on-device bitmap font — so what lands in
//! `docs/renders/portrait-screens/` is what the panel will draw.
//!
//! Usage:
//!
//! ```sh
//! cargo run -p ui_sim --bin portrait_capture -- message_view
//! ```
//!
//! One screen per invocation, because Slint enforces a process-wide `Platform`
//! singleton — the same constraint `golden_capture` works under (see
//! `ui_sim/src/golden.rs`'s module doc).
//!
//! # Why this binary is not named `*_render` and not in the golden gate
//!
//! `ui_sim::golden`'s `every_render_binary_has_a_golden_rig` test requires
//! every `src/bin/*_render.rs` to map to a golden rig, so that a new render
//! path cannot silently escape the pixel gate. The portrait screens have no
//! golden baseline yet — ADR-0018 D8 schedules the per-(board, orientation)
//! golden axis as its own change, and this change must leave
//! `ui_sim/tests/golden/framebuffers.golden` untouched. This binary is
//! therefore listed in that test's `PORTRAIT_RENDER_BINS` allow-list *with a
//! reason*, rather than renamed to dodge the check: the guard still fails for
//! any new binary that neither maps to a rig nor appears on that list.

use std::path::PathBuf;

use ui_sim::admin_menu_portrait_promo::{AdminMenuPortraitPromoFrame, PromoAdminState};
use ui_sim::gps_status_portrait_promo::GpsStatusPortraitPromoFrame;
use ui_sim::lock_portrait_promo::LockPortraitPromoFrame;
use ui_sim::message_view_portrait_promo::{
    framebuffer_to_rgb_image, MessageViewPortraitPromoFrame, PromoMessage,
};
use ui_sim::pin_entry_portrait_promo::PinEntryPortraitPromoFrame;
use ui_sim::splash_portrait_promo::SplashPortraitPromoFrame;
use ui_sim::unprovisioned_portrait_promo::UnprovisionedPortraitPromoFrame;

/// Device public key shown on the unprovisioned capture — 64 hex characters,
/// the real `set_pubkey_hex` payload shape, so the reviewed frame shows the
/// wrapped key in full rather than a shortened placeholder.
const PROMO_PUBKEY_HEX: &str = "3f9a2c7d81b4e60a5d3c9f27b8e14a6c0d5f9b3e7a2c8d14f60b9e3a5c7d2f81";

/// Every screen this binary can render, in help-message order.
const SCREENS: &[&str] = &[
    "message_view",
    "admin_menu",
    "gps_status",
    "pin_entry",
    "lock",
    "splash",
    "unprovisioned",
];

fn main() {
    let mut args = std::env::args().skip(1);
    let screen = args.next().unwrap_or_else(|| {
        eprintln!("usage: portrait_capture <screen>\nknown screens: {SCREENS:?}");
        std::process::exit(2);
    });
    if let Some(extra) = args.next() {
        eprintln!("portrait_capture: unexpected extra argument {extra:?}");
        std::process::exit(2);
    }

    let (img, width, height) = match screen.as_str() {
        "message_view" => {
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
                    PromoMessage {
                        text: "Also - clear skies forecast for the meteor shower this weekend!",
                        from_name: "",
                        time_str: "2:19p",
                        is_ours: false,
                        delivery_state: 0,
                    },
                ],
            );
            frame.set_signal_level(4);
            frame.set_battery_level(4);
            // Settle the 200ms one-shot entry fade — the capture must show the
            // settled composition, not a mid-fade frame.
            std::thread::sleep(std::time::Duration::from_millis(250));
            let fb = frame.render();
            (
                framebuffer_to_rgb_image(
                    &fb,
                    ui_sim::message_view_portrait_promo::WIDTH,
                    ui_sim::message_view_portrait_promo::HEIGHT,
                ),
                ui_sim::message_view_portrait_promo::WIDTH,
                ui_sim::message_view_portrait_promo::HEIGHT,
            )
        }
        "pin_entry" => {
            let frame = PinEntryPortraitPromoFrame::new();
            frame.set_menu_title("Admin Menu");
            // Half-entered PIN: shows both the filled/empty dot states and the
            // disabled confirm key.
            frame.set_digits_entered(2);
            std::thread::sleep(std::time::Duration::from_millis(250));
            let fb = frame.render();
            (
                framebuffer_to_rgb_image(
                    &fb,
                    ui_sim::pin_entry_portrait_promo::WIDTH,
                    ui_sim::pin_entry_portrait_promo::HEIGHT,
                ),
                ui_sim::pin_entry_portrait_promo::WIDTH,
                ui_sim::pin_entry_portrait_promo::HEIGHT,
            )
        }
        "lock" => {
            let frame = LockPortraitPromoFrame::new();
            // Two waiting messages (the D5 count-only badge) and one digit
            // entered, so both dot states are in the reviewed frame.
            frame.set_unread_count(2);
            frame.set_digits_entered(1);
            std::thread::sleep(std::time::Duration::from_millis(250));
            let fb = frame.render();
            (
                framebuffer_to_rgb_image(
                    &fb,
                    ui_sim::lock_portrait_promo::WIDTH,
                    ui_sim::lock_portrait_promo::HEIGHT,
                ),
                ui_sim::lock_portrait_promo::WIDTH,
                ui_sim::lock_portrait_promo::HEIGHT,
            )
        }
        "gps_status" => {
            let frame = GpsStatusPortraitPromoFrame::new();
            // A stale-fix snapshot: the aged coordinate line is the one string
            // that elides at 240px, so the reviewed render shows that case
            // rather than hiding it.
            frame.set_status_texts(
                "Fix acquired",
                "8 satellites",
                "48.117300, 11.516667 (age 42s)",
            );
            frame.set_clock_texts("GPS time", "2026-07-15 14:32:10 UTC", "synced 5s ago");
            frame.set_signal_level(4);
            frame.set_battery_level(4);
            std::thread::sleep(std::time::Duration::from_millis(250));
            let fb = frame.render();
            (
                framebuffer_to_rgb_image(
                    &fb,
                    ui_sim::gps_status_portrait_promo::WIDTH,
                    ui_sim::gps_status_portrait_promo::HEIGHT,
                ),
                ui_sim::gps_status_portrait_promo::WIDTH,
                ui_sim::gps_status_portrait_promo::HEIGHT,
            )
        }
        "admin_menu" => {
            let frame = AdminMenuPortraitPromoFrame::new();
            // The default settings state, with the battery row carrying a
            // realistic (long) HIL state vector so the value line's elide is
            // visible in the reviewed render.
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
                // A realistic (long) HIL state vector, so the value line's
                // elide is visible in the reviewed render.
                battery_display: "0x0 battery present, 3.92V",
            });
            // Highlight the first toggle row, but do NOT scroll: the reviewed
            // render should show the top of the list (including the battery
            // info row with its long value), which is what the scroll-into-view
            // path would hide.
            frame.set_selected_index(0);
            std::thread::sleep(std::time::Duration::from_millis(250));
            let fb = frame.render();
            (
                framebuffer_to_rgb_image(
                    &fb,
                    ui_sim::admin_menu_portrait_promo::WIDTH,
                    ui_sim::admin_menu_portrait_promo::HEIGHT,
                ),
                ui_sim::admin_menu_portrait_promo::WIDTH,
                ui_sim::admin_menu_portrait_promo::HEIGHT,
            )
        }
        "splash" => {
            let frame = SplashPortraitPromoFrame::new();
            // The real release-build version line, sourced from the workspace
            // version at compile time — the SAME seam and the same shape
            // `splash_promo_render.rs` (the landscape promo) uses, so the two
            // boards' gallery images agree and this render tracks the current
            // release instead of re-staling at the next one. On the device
            // this is exactly what a release build prints: `release.yml` sets
            // `MESHCADET_RELEASE_VERSION` to the `vX.Y.Z` release tag and
            // `firmware/build.rs::emit_build_version` emits it verbatim
            // (dev builds pass a bare short SHA instead, no "v", no semver).
            //
            // Deliberately NOT a hand-written placeholder: this PNG is
            // user-facing (site/assets/heltec-splash.png), and a
            // `"v<semver> (<short-sha>)"` literal is a shape the boot path
            // cannot produce at all (no build emits semver-plus-hash). The
            // long-payload case such a literal was standing in for is still
            // covered, where it belongs: `ui_sim/tests/portrait_splash.rs` pins
            // a 16-character width-stress fixture and asserts the version
            // line's width, centring and clearance against it, so the layout
            // bound is tested without a fabricated string landing in a shipped
            // image. Rendered as the "static-complete" first frame — see the
            // rig's doc.
            frame.set_version(concat!("v", env!("CARGO_PKG_VERSION")));
            // Settle the 450ms mascot bob-in and the 200ms entry fade.
            std::thread::sleep(std::time::Duration::from_millis(500));
            let fb = frame.render();
            (
                framebuffer_to_rgb_image(
                    &fb,
                    ui_sim::splash_portrait_promo::WIDTH,
                    ui_sim::splash_portrait_promo::HEIGHT,
                ),
                ui_sim::splash_portrait_promo::WIDTH,
                ui_sim::splash_portrait_promo::HEIGHT,
            )
        }
        "unprovisioned" => {
            let frame = UnprovisionedPortraitPromoFrame::new();
            frame.set_pubkey_hex(PROMO_PUBKEY_HEX);
            // Settle the 1200ms glow-in, the 450ms bob and the 200ms fade —
            // the capture must show the settled composition.
            std::thread::sleep(std::time::Duration::from_millis(1300));
            let fb = frame.render();
            (
                framebuffer_to_rgb_image(
                    &fb,
                    ui_sim::unprovisioned_portrait_promo::WIDTH,
                    ui_sim::unprovisioned_portrait_promo::HEIGHT,
                ),
                ui_sim::unprovisioned_portrait_promo::WIDTH,
                ui_sim::unprovisioned_portrait_promo::HEIGHT,
            )
        }
        other => {
            eprintln!("portrait_capture: unknown screen {other:?}; expected one of {SCREENS:?}");
            std::process::exit(2);
        }
    };

    let out_path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "..",
        "docs",
        "renders",
        "portrait-screens",
        &format!("{screen}.png"),
    ]
    .iter()
    .collect();
    std::fs::create_dir_all(out_path.parent().unwrap())
        .expect("create docs/renders/portrait-screens");
    img.save(&out_path).expect("write portrait render PNG");
    println!("wrote {} ({}x{})", out_path.display(), width, height);
}
