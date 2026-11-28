// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof for the Heltec's compose screen **with its on-screen
//! keyboard**: layout geometry, the pressed-key feedback, draft visibility,
//! caret-following scroll, and the text-routing semantics the keyboard's
//! payloads produce in the real `TextInput`.
//!
//! Why one test function: Slint allows exactly one `Platform` per process and
//! `cargo test` runs every `#[test]` in a file in the same process, so a second
//! `ComposeHeltecPromoFrame::new()` would panic with `AlreadySet`. Same idiom
//! `compose_picker_categories.rs` documents.
//!
//! What this does **not** prove: that the firmware binary paints this frame
//! (the rig is host markup), or that `UiRuntime::handle_osk_key` compiles for
//! the board (the ESP build does). The payload → physical-key-action mapping is
//! pinned by `firmware_core::ui::compose`'s `osk_key_action` unit tests; this
//! file proves the Slint side emits those payloads and that dispatching them
//! into the real `TextInput` produces the documented editing behaviour.
//!
//! # Regenerating the committed render
//!
//! ```sh
//! MESHCADET_WRITE_RENDER=1 cargo test -p ui_sim --test compose_heltec_osk
//! ```
//!
//! writes `docs/renders/compose-heltec-osk.png` (320x240, draft "Hello from
//! the Heltec"). A normal `cargo test` run never writes it.

use std::collections::HashSet;

use slint::platform::software_renderer::Rgb565Pixel;
use ui_sim::compose_heltec_promo::{
    cell_x, cell_x_row2, framebuffer_to_rgb_image, modifier_x, return_x, row_y, space_x,
    ComposeHeltecPromoFrame, HEIGHT, KEYBOARD_TOP, KEY_PITCH, ROW_HEIGHT, WIDTH,
};

/// RGB565 for `Theme.surface-raised` (#1e2a38) — the unpressed letter key face.
const SURFACE_RAISED_RGB565: u16 = 0x1947;
/// RGB565 for `Theme.brand-signal` (#00b4ff) — the pressed key face.
const BRAND_SIGNAL_RGB565: u16 = 0x05BF;

fn count_colour(fb: &[Rgb565Pixel], x0: u32, y0: u32, w: u32, h: u32, rgb565: u16) -> usize {
    let mut n = 0;
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            if fb[(y * WIDTH + x) as usize].0 == rgb565 {
                n += 1;
            }
        }
    }
    n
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
            if a[(y * WIDTH + x) as usize].0 != b[(y * WIDTH + x) as usize].0 {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn heltec_compose_with_osk() {
    let frame = ComposeHeltecPromoFrame::new();
    frame.set_to_name("Alice");

    // ── 1. Geometry: the sheet is 4 rows of 39 px below a 48 px draft strip ──
    assert_eq!((WIDTH, HEIGHT), (320, 240));
    assert_eq!(KEYBOARD_TOP, 84.0, "header 36 + draft strip 48");
    assert_eq!(ROW_HEIGHT, 39.0);
    assert_eq!(
        4.0 * ROW_HEIGHT,
        (HEIGHT as f32) - KEYBOARD_TOP,
        "the sheet must exactly fill the frame below the draft strip"
    );
    assert_eq!(
        KEY_PITCH * 10.0,
        WIDTH as f32,
        "10 columns of 32 px pitch are the whole 320 px width — the arithmetic \
         ADR-0018 D6 records, not a chosen key size"
    );

    // ── 2. The committed PNG (opt-in, rendered before any latch is set) ─────
    if std::env::var("MESHCADET_WRITE_RENDER").as_deref() == Ok("1") {
        frame.set_draft("Hello from the Heltec");
        frame.move_cursor_to_end();
        let fb = frame.render();
        let img = framebuffer_to_rgb_image(&fb, WIDTH, HEIGHT);
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/renders/compose-heltec-osk.png");
        std::fs::create_dir_all(out.parent().unwrap()).expect("create docs/renders");
        img.save_with_format(&out, image::ImageFormat::Png)
            .expect("write render PNG");
        println!("wrote {}", out.display());
        frame.set_draft("");
    }

    // ── 3. Typing: taps land in the draft through the real TextInput ────────
    let fb_rest = frame.render();
    assert!(fb_rest.iter().any(|px| px.0 != fb_rest[0].0), "blank frame");

    // QWERTY row 1 is "qwertyuiop" (0..=9); row 2 is "asdfghjkl" (9 keys,
    // starting at x = 16); row 3 is "zxcvbnm" after the 48 px shift key.
    frame.tap(cell_x_row2(5), row_y(1)); // h
    frame.tap(cell_x_row2(0), row_y(1)); // a
    frame.tap(48.0 + KEY_PITCH / 2.0, row_y(2)); // z
    assert_eq!(frame.get_draft(), "haz");

    // Shift is a one-shot: tap SH, then 'i' (row 1, col 7) → "hazI"; the next
    // letter is lower case again.
    frame.tap(modifier_x(0.0), row_y(2)); // SH
    frame.tap(cell_x(7), row_y(0)); // I
    frame.tap(cell_x(8), row_y(0)); // o
    assert_eq!(frame.get_draft(), "hazIo");

    // Backspace (DEL, right of row 3) deletes one character.
    frame.tap(modifier_x(320.0 - 48.0), row_y(2)); // DEL
    assert_eq!(frame.get_draft(), "hazI");

    // Space bar emits a space.
    frame.tap(space_x(), row_y(3));
    assert_eq!(frame.get_draft(), "hazI ");

    // ── 4. Selection semantics: DEL removes the whole selection ────────────
    frame.set_draft("hello world");
    frame.select_all();
    frame.tap(modifier_x(320.0 - 48.0), row_y(2)); // DEL
    assert_eq!(
        frame.get_draft(),
        "",
        "backspace must delete the selection when there is one, exactly like \
         the physical keyboard's Key::Backspace (Slint TextInput::select_and_delete)"
    );

    // ...and a single character when there is none.
    frame.set_draft("hello");
    frame.move_cursor_to_end();
    frame.tap(modifier_x(320.0 - 48.0), row_y(2)); // DEL
    assert_eq!(frame.get_draft(), "hell");

    // Inserting a character with a live selection replaces it, the other half
    // of the caret/selection semantics the physical path has.
    frame.set_draft("hello");
    frame.select_all();
    frame.tap(cell_x_row2(0), row_y(1)); // a
    assert_eq!(frame.get_draft(), "a");

    // ── 5. Layers: 123 inserts digits, #+= the deep symbols, ABC returns ────
    frame.set_draft("");
    frame.tap(modifier_x(0.0), row_y(3)); // 123
    frame.tap(cell_x(9), row_y(0)); // '0'
    frame.tap(cell_x(0), row_y(1)); // '.'
    assert_eq!(frame.get_draft(), "0.");

    frame.tap(modifier_x(0.0), row_y(3)); // #+=
    frame.tap(cell_x(8), row_y(0)); // '|'
    frame.tap(cell_x(6), row_y(1)); // ':'
    assert_eq!(frame.get_draft(), "0.|:");

    frame.tap(modifier_x(0.0), row_y(3)); // back to ABC
    frame.tap(cell_x(0), row_y(0)); // q
    assert_eq!(frame.get_draft(), "0.|:q");

    // ── 6. Pressed feedback: a held key cell recolours, nothing else moves ──
    frame.set_draft("");
    let rest = frame.render();
    // 'q' cell: x 0..32, y 84..123.
    let rest_raised = count_colour(&rest, 0, 84, 32, 39, SURFACE_RAISED_RGB565);
    assert!(
        rest_raised > 400,
        "an unpressed key must render as the surface-raised face (saw {rest_raised} px)"
    );
    assert_eq!(
        count_colour(&rest, 0, 84, 32, 39, BRAND_SIGNAL_RGB565),
        0,
        "no key may be pressed at rest"
    );

    frame.press(cell_x(0), row_y(0));
    let down = frame.render();
    let down_pressed = count_colour(&down, 0, 84, 32, 39, BRAND_SIGNAL_RGB565);
    let down_raised = count_colour(&down, 0, 84, 32, 39, SURFACE_RAISED_RGB565);
    assert!(
        down_pressed > 400,
        "the held key must show the pressed fill (saw {down_pressed} px)"
    );
    assert!(
        down_raised < 50,
        "the held key's rest fill must be replaced, not overlaid (saw {down_raised} px)"
    );
    assert_eq!(
        count_colour(&down, 32, 84, WIDTH - 32, 39, BRAND_SIGNAL_RGB565),
        0,
        "only the pressed key may show the pressed fill"
    );
    frame.release(cell_x(0), row_y(0));
    let released = frame.render();
    assert_eq!(
        count_colour(&released, 0, 84, 32, 39, BRAND_SIGNAL_RGB565),
        0,
        "releasing the key must clear the pressed fill"
    );

    // ── 7. The draft stays visible in its own strip while typing ───────────
    frame.set_draft("");
    let fb_blank = frame.render();
    frame.set_draft("Hello");
    let fb_typed = frame.render();
    let draft_diff = count_differing(&fb_blank, &fb_typed, 0, 36, WIDTH, KEYBOARD_TOP as u32);
    assert!(
        draft_diff > 40,
        "typed draft must paint inside the 48 px strip above the sheet (saw {draft_diff} changed px)"
    );
    // Typing must not move or repaint the sheet — except the GO key, whose
    // armed fill is bound to the draft being non-empty (that is feedback, not
    // a re-layout). Everything left of the GO cell must be identical.
    assert_eq!(
        count_differing(&fb_blank, &fb_typed, 0, KEYBOARD_TOP as u32, 256, HEIGHT),
        0,
        "typing must not repaint the keyboard sheet"
    );
    assert!(
        count_differing(
            &fb_blank,
            &fb_typed,
            256,
            KEYBOARD_TOP as u32,
            WIDTH,
            HEIGHT
        ) > 100,
        "the GO key must change to its armed fill when the draft becomes non-empty"
    );

    // ── 8. Caret-following: a long draft scrolls, a short one returns to 0 ──
    frame.set_draft(&"word ".repeat(40)); // 200 chars ≈ 10+ wrapped lines
    frame.move_cursor_to_end();
    frame.render();
    assert!(
        frame.draft_scroll_y() > 0.0,
        "moving the caret to the end of a long draft must scroll the strip \
         (saw scroll-y {})",
        frame.draft_scroll_y()
    );
    frame.set_draft("short");
    frame.move_cursor_to_end();
    frame.render();
    assert_eq!(
        frame.draft_scroll_y(),
        0.0,
        "a draft that fits must scroll back to the top"
    );

    // The composition actually painted content (not one flat colour).
    let colours: HashSet<u16> = frame.render().iter().map(|px| px.0).collect();
    assert!(
        colours.len() > 16,
        "the frame painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );

    // ── 9. Return: GO fires once, and the screen's latch stops a re-tap ────
    frame.set_draft("x");
    assert_eq!(frame.return_presses(), 0);
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.return_presses(),
        1,
        "GO with a non-empty draft must reach the runtime's intercepted-Return path"
    );
    // A second tap inside the 450 ms deferred-navigation window must not queue
    // a duplicate send — the same `sent` latch the T-Deck Send pill has.
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.return_presses(),
        1,
        "the GO key must latch off after the first send"
    );

    // Note: an empty draft's GO tap still *emits* the return callback (the key
    // is visually unarmed, not disabled); refusing to send it is the Rust
    // side's guard — `compose_return_should_send`, host-tested in
    // `firmware-core::ui::compose`.
}
