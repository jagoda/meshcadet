// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof for the Heltec Compose screen's **emoji picker**: the
//! shared `EmojiPickerGrid` (`firmware/src/ui/emoji_picker.slint`) mounted in
//! the 156 px band the on-screen keyboard occupies, with the draft strip
//! still visible above it.
//!
//! # What this pins
//!
//! * The 😀 toggle at the draft strip's trailing edge mounts the picker in
//!   the same band the OSK occupied (y = 84..240) and swaps nothing else:
//!   the draft strip's 48 px, and the draft text inside it, are unchanged
//!   across the open (asserted as a pixel-identical region left of the
//!   toggle's lane).
//! * A cell tap inserts its codepoint at the end of the draft and auto-closes
//!   the picker (`root.draft += cp; field.move-cursor-to-end();
//!   root.picker_open = false;`), returning the OSK to the band.
//! * A second tap on the toggle closes the picker without touching the draft.
//! * The picker occupies the OSK's pixel row: at (5, 90) the frame is a key
//!   face (`Theme.surface-raised`) at rest and the picker's active tab
//!   (`Theme.brand-signal`) while open.
//!
//! The rig (`ui_sim::compose_heltec_promo`) is bound to the firmware markup
//! by `xtask verify-screen-markup-drift`, and the picker it mounts is the
//! same shared file the firmware compiles — not a copy — so these assertions
//! run against the device's own picker geometry, cell size, Flickable and
//! tab strip. Cell rasters in the rig are synthetic per-codepoint swatches
//! (the firmware's Noto colour atlas is `firmware/`-build-only; see
//! `compose_heltec_promo.rs`'s module doc); the codepoints, touch targets and
//! layout are real.
//!
//! # The render probe (opt-in, NOT part of the golden gate)
//!
//! ```sh
//! MESHCADET_WRITE_RENDER=1 cargo test -p ui_sim --test compose_heltec_picker
//! ```
//!
//! writes `docs/renders/compose-heltec-picker-probe-synthetic.png` (320x240,
//! picker open, draft in the strip). It is a review render, not a pixel
//! oracle: the cells are the synthetic swatches above, so the PNG proves the
//! *layout* (156 px band, tab row, 5-column grid, toggle state, draft strip)
//! and shows where colour cells sit, not the device's emoji art. The cells are
//! deterministic colour swatches standing in for the atlas; a real device
//! photo/screenshot is still required before this render appears anywhere
//! user-facing. A plain `cargo test` run never writes it, and
//! `ui_sim/tests/golden/framebuffers.golden` is not touched by this file.
//!
//! One test function per file: Slint allows exactly one `Platform` per
//! process, and `cargo test` runs one binary's tests in a single process (see
//! `compose_heltec_osk.rs`'s module doc for the same constraint).

use protocol::emoji::{EMOJI_CATEGORIES, EMOJI_TABLE};
use slint::platform::software_renderer::Rgb565Pixel;
use ui_sim::compose_heltec_promo::{
    framebuffer_to_rgb_image, picker_col_center_x, picker_row_center_y, picker_toggle_center,
    ComposeHeltecPromoFrame, HEIGHT, KEYBOARD_TOP, PICKER_TOP, WIDTH,
};

/// RGB565 for `Theme.surface-raised` (#1e2a38) — the OSK's unpressed key face.
const SURFACE_RAISED_RGB565: u16 = 0x1947;
/// RGB565 for `Theme.brand-signal` (#00b4ff) — the active picker tab's fill.
const BRAND_SIGNAL_RGB565: u16 = 0x05BF;

fn pixel(fb: &[Rgb565Pixel], x: u32, y: u32) -> u16 {
    fb[(y * WIDTH + x) as usize].0
}

fn count_differing(
    a: &[Rgb565Pixel],
    b: &[Rgb565Pixel],
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
) -> usize {
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            if pixel(a, x, y) != pixel(b, x, y) {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn picker_swaps_the_osk_band_and_inserts_on_a_cell_tap() {
    let frame = ComposeHeltecPromoFrame::new();
    frame.set_to_name("Alice");
    frame.set_draft("Meet you at the ridge ");

    // ── 1. At rest: the on-screen keyboard owns the 156 px band ────────────
    let rest = frame.render();
    assert!(!frame.picker_open(), "the picker starts closed");
    // (5, 90) is inside the 'q' key's face, clear of its glyph ink.
    assert_eq!(
        pixel(&rest, 5, 90),
        SURFACE_RAISED_RGB565,
        "at rest the band below the draft strip is the OSK's key row"
    );

    // ── 2. Toggle open: the picker takes the same band ────────────────────
    let (toggle_x, toggle_y) = picker_toggle_center();
    frame.tap(toggle_x, toggle_y);
    frame.render();
    assert!(
        frame.picker_open(),
        "tapping the 😀 toggle at ({toggle_x}, {toggle_y}) must open the picker"
    );

    // Let the shared component's 200 ms reveal fade settle before sampling.
    // Deliberately sleep past Slint's default 500 ms caret-blink toggle too:
    // the host rig platform disables the blink cycle (`cursor_flash_cycle`
    // returns `Duration::ZERO`), so the draft-strip pixel comparison below
    // must not depend on which side of a blink boundary this lands on.
    std::thread::sleep(std::time::Duration::from_millis(600));
    let open = frame.render();

    // The OSK is gone and the picker's active tab is in its row.
    assert_eq!(
        pixel(&open, 5, 90),
        BRAND_SIGNAL_RGB565,
        "while open, y=84..108 is the picker's tab strip (Faces = active tab), \
         not the OSK's 'q' key"
    );
    assert!(
        count_differing(&rest, &open, 0, KEYBOARD_TOP as u32, WIDTH, HEIGHT) > 5_000,
        "opening the picker must repaint the 156 px band"
    );

    // The draft strip's content, left of the toggle's 36 px lane, is
    // untouched: the draft text and its 48 px strip do not move.
    assert_eq!(
        count_differing(&rest, &open, 0, 36, 278, KEYBOARD_TOP as u32),
        0,
        "opening the picker must not repaint or reflow the draft strip"
    );
    // ...while the toggle itself flips to its open fill.
    assert_eq!(
        pixel(&open, 296, 48),
        BRAND_SIGNAL_RGB565,
        "the open picker's toggle shows the brand-signal fill"
    );

    // ── 3. The 156 px band is exactly the OSK's: 24 px tabs + 132 px grid ──
    assert_eq!(
        PICKER_TOP, KEYBOARD_TOP,
        "the picker starts where the keyboard sheet starts (36 + 48 px)"
    );
    assert_eq!(
        HEIGHT as f32 - PICKER_TOP,
        156.0,
        "the shared component is mounted at the Heltec band height"
    );

    // ── 4. The render probe (opt-in; never part of the golden gate) ────────
    if std::env::var("MESHCADET_WRITE_RENDER").as_deref() == Ok("1") {
        let img = framebuffer_to_rgb_image(&open, WIDTH, HEIGHT);
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/renders/compose-heltec-picker-probe-synthetic.png");
        std::fs::create_dir_all(out.parent().unwrap()).expect("create docs/renders");
        img.save_with_format(&out, image::ImageFormat::Png)
            .expect("write picker render PNG");
        println!("wrote {}", out.display());
    }

    // ── 5. A cell tap inserts its codepoint and auto-closes ───────────────
    //
    // Category 0 (Faces) is active and its first row is unscrolled, so cell
    // (row 0, col 0) is at the grid's first slot. The expected codepoint is
    // the table's first Faces entry — the same order
    // `ui/emoji_picker.rs::cells_for_category` preserves.
    let expected = EMOJI_TABLE
        .iter()
        .find(|e| e.category == EMOJI_CATEGORIES[0])
        .expect("Faces category has entries")
        .codepoint
        .to_string();
    let (cell_x, cell_y) = (
        picker_col_center_x(0),
        picker_row_center_y(0, 0.0), // unscrolled viewport
    );
    frame.tap(cell_x, cell_y);
    frame.render();

    assert_eq!(
        frame.get_draft(),
        format!("Meet you at the ridge {expected}"),
        "tapping picker cell (0, 0) at ({cell_x}, {cell_y}) must append its codepoint \
         to the draft"
    );
    assert!(
        !frame.picker_open(),
        "picking a cell must auto-close the picker"
    );
    let closed = frame.render();
    assert_eq!(
        pixel(&closed, 5, 90),
        SURFACE_RAISED_RGB565,
        "closing the picker must put the OSK back in the 156 px band"
    );

    // ── 6. Re-open, then dismiss with the toggle: draft untouched ─────────
    frame.tap(toggle_x, toggle_y);
    frame.render();
    assert!(frame.picker_open(), "the toggle must re-open the picker");
    let reopened = frame.render();
    frame.tap(toggle_x, toggle_y);
    frame.render();
    assert!(
        !frame.picker_open(),
        "a second toggle tap must dismiss the picker"
    );
    assert_eq!(
        frame.get_draft(),
        format!("Meet you at the ridge {expected}"),
        "dismissing the picker must leave the draft exactly as it was"
    );
    let dismissed = frame.render();
    assert_eq!(
        count_differing(&reopened, &dismissed, 0, 36, 278, KEYBOARD_TOP as u32),
        0,
        "open -> dismiss must not repaint the draft strip's content"
    );
}
