// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof that the PORTRAIT unprovisioned composition lays out and
//! keeps all of its information at 240px wide.
//!
//! There is deliberately **no portrait golden baseline** here (ADR-0018 D8 is
//! its own change), and the landscape T-Deck baseline is not this file's
//! concern. What this test pins is the instruction the screen exists to
//! deliver — "this device is not provisioned; here is what to do and the key
//! the admin needs":
//!
//! 1. the frame is 240x320 and the composition painted;
//! 2. the "MeshCadet" wordmark fits and is centred;
//! 3. the instruction is painted as two lines (both halves of the sentence
//!    "Ask an admin to connect / via USB to set up." survive);
//! 4. the 64-character device key wraps into two lines inside the 12px side
//!    insets, and its LAST character is painted — proven by re-rendering a
//!    key that differs only in its final hex digit and requiring the frame to
//!    change. A key clipped at the right edge (the failure mode a 240px frame
//!    invites) would render identically;
//! 5. the diagnostics RX row is genuinely gated: absent from the default
//!    composition, present once a diagnostics build turns it on.
//!
//! Runs in its own process (one Slint `Platform` per process — see
//! `ui_sim/src/unprovisioned_portrait_promo.rs`'s module doc).

use std::collections::HashSet;

use slint::platform::software_renderer::Rgb565Pixel;

use ui_sim::unprovisioned_portrait_promo::{UnprovisionedPortraitPromoFrame, HEIGHT, WIDTH};

/// Expand a `#rrggbb` theme literal the way RGB565 quantisation + the
/// software renderer's 5/6/5 → 8/8/8 expansion does.
fn theme_rgb565(hex: &str) -> (u8, u8, u8) {
    let v = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
    let (r5, g6, b5) = (v(0) >> 3, v(2) >> 2, v(4) >> 3);
    (
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    )
}

fn pixel(fb: &[Rgb565Pixel], x: u32, y: u32) -> (u8, u8, u8) {
    let px = fb[(y * WIDTH + x) as usize];
    let (r5, g6, b5) = ((px.0 >> 11) & 0x1F, (px.0 >> 5) & 0x3F, px.0 & 0x1F);
    (
        ((r5 << 3) | (r5 >> 2)) as u8,
        ((g6 << 2) | (g6 >> 4)) as u8,
        ((b5 << 3) | (b5 >> 2)) as u8,
    )
}

/// Contiguous row bands (first row, last row, min x, max x, pixel count) of
/// pixels exactly matching `rgb`.
fn bands(fb: &[Rgb565Pixel], rgb: (u8, u8, u8), y_lo: u32, y_hi: u32) -> Vec<(u32, u32, u32, u32)> {
    let mut out: Vec<(u32, u32, u32, u32)> = Vec::new();
    for y in y_lo..y_hi.min(HEIGHT) {
        let xs: Vec<u32> = (0..WIDTH).filter(|&x| pixel(fb, x, y) == rgb).collect();
        let Some((&lo, &hi)) = xs.first().zip(xs.last()) else {
            continue;
        };
        match out.last_mut() {
            Some(last) if last.1 + 1 == y => {
                last.1 = y;
                last.2 = last.2.min(lo);
                last.3 = last.3.max(hi);
            }
            _ => out.push((y, y, lo, hi)),
        }
    }
    out
}

/// [`bands`] with row bands separated by at most `max_gap` blank rows merged.
/// Needed because exact-colour matching catches a glyph run's solid interior
/// rows but not its anti-aliased top/bottom row, which can leave a one-row
/// stray band (e.g. a descender row above the instruction's first line).
fn merged_bands(
    fb: &[Rgb565Pixel],
    rgb: (u8, u8, u8),
    y_lo: u32,
    y_hi: u32,
    max_gap: u32,
) -> Vec<(u32, u32, u32, u32)> {
    let mut out: Vec<(u32, u32, u32, u32)> = Vec::new();
    for (top, bottom, left, right) in bands(fb, rgb, y_lo, y_hi) {
        match out.last_mut() {
            Some(last) if top <= last.1 + 1 + max_gap => {
                last.1 = bottom;
                last.2 = last.2.min(left);
                last.3 = last.3.max(right);
            }
            _ => out.push((top, bottom, left, right)),
        }
    }
    out
}

/// A 64-hex-character device key — the real `set_pubkey_hex` payload shape.
const PUBKEY_A: &str = "3f9a2c7d81b4e60a5d3c9f27b8e14a6c0d5f9b3e7a2c8d14f60b9e3a5c7d2f81";
/// Same key with only its FINAL hex digit changed.
const PUBKEY_B: &str = "3f9a2c7d81b4e60a5d3c9f27b8e14a6c0d5f9b3e7a2c8d14f60b9e3a5c7d2f82";

#[test]
fn portrait_unprovisioned_keeps_every_fact_at_240px() {
    assert_eq!(PUBKEY_A.len(), 64);
    assert_eq!(&PUBKEY_A[..63], &PUBKEY_B[..63]);
    assert_ne!(PUBKEY_A, PUBKEY_B);

    let frame = UnprovisionedPortraitPromoFrame::new();
    frame.set_pubkey_hex(PUBKEY_A);

    // Settle the 1200ms glow-in, 450ms mascot bob and 200ms reveal fade.
    std::thread::sleep(std::time::Duration::from_millis(1300));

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
        "portrait unprovisioned painted only {} distinct colours — layout likely collapsed",
        colours.len()
    );

    // ── Wordmark: fits and is centred ──────────────────────────────────────
    // brand-signal is the wordmark's colour; the Cadet visor also uses it, so
    // measure below it (the mascot block ends above y=110 at this frame's
    // layout — a single band in 110..165 is the wordmark).
    let brand = theme_rgb565("00b4ff");
    let wordmark = merged_bands(&fb, brand, 110, 165, 2);
    assert_eq!(
        wordmark.len(),
        1,
        "expected exactly one wordmark row band in 110..165, found {wordmark:?}"
    );
    let (w_top, w_bottom, w_left, w_right) = wordmark[0];
    let (w_width, w_centre) = (w_right - w_left + 1, (w_left + w_right) / 2);
    assert!(
        (130..=190).contains(&w_width),
        "28px \"MeshCadet\" should measure ~155px at the on-device font; measured {w_width}px"
    );
    assert!(
        w_width < WIDTH - 24,
        "wordmark ({w_width}px) must leave a 12px inset each side of {WIDTH}px"
    );
    assert!(
        w_centre.abs_diff(WIDTH / 2) <= 3,
        "wordmark centre {w_centre} must be centred on the {WIDTH}px frame (±3px)"
    );
    assert!(w_bottom > w_top + 12, "wordmark rows look clipped");

    // ── Instruction: two painted lines, both parts of the sentence ─────────
    let secondary = theme_rgb565("a0a8b0");
    let instruction = merged_bands(&fb, secondary, w_bottom + 1, 230, 2);
    assert_eq!(
        instruction.len(),
        2,
        "the instruction must be two painted lines (\"Ask an admin to connect\" / \
         \"via USB to set up.\"), found {instruction:?}"
    );
    for (top, bottom, left, right) in &instruction {
        assert!(bottom > top, "instruction line {top}..{bottom} is empty");
        assert!(
            *left >= 8 && *right < WIDTH - 8,
            "instruction line at {top}..{bottom} runs into the frame edge ({left}..{right})"
        );
    }

    // ── Device key: wrapped into two lines inside the insets ───────────────
    // The muted token covers both the "Device key:" label and the key itself;
    // the label sits above y=240 and the wrapped key below it (measured
    // geometry of this composition, not an assumption about the font).
    let muted = theme_rgb565("606870");
    assert!(
        !bands(&fb, muted, 200, 240).is_empty(),
        "the \"Device key:\" label must be painted above the key"
    );
    let key_lines = merged_bands(&fb, muted, 240, HEIGHT, 2);
    assert_eq!(
        key_lines.len(),
        2,
        "the 64-character key must wrap into exactly two painted lines inside \
         {WIDTH}px, found {key_lines:?}"
    );
    for (top, bottom, left, right) in &key_lines {
        assert!(
            *left >= 12 && *right < WIDTH - 12,
            "key line {top}..{bottom} reaches {left}..{right}, outside the 12px insets"
        );
    }
    assert!(
        key_lines[1].0 > key_lines[0].1 + 1,
        "the two key lines must be separate row bands, got {key_lines:?}"
    );

    // The completeness proof: a key that differs only in its LAST hex digit
    // must change the framebuffer. A key whose tail was clipped (the 240px
    // failure mode) would render identically.
    frame.set_pubkey_hex(PUBKEY_B);
    let fb_b = frame.render();
    let changed = fb
        .iter()
        .zip(fb_b.iter())
        .filter(|(a, b)| a.0 != b.0)
        .count();
    assert!(
        changed >= 3,
        "changing the key's last hex digit changed only {changed} pixel(s) — the tail \
         of the device key is not being painted (clipped or elided)"
    );

    // ── Diagnostics row is gated, not merely blank ─────────────────────────
    let ok = theme_rgb565("00ff00");
    assert!(
        bands(&fb, ok, 0, HEIGHT).is_empty(),
        "the RX counter must paint nothing in the default (non-diagnostics) composition"
    );
    frame.set_diagnostics("RX: 1234 bytes");
    std::thread::sleep(std::time::Duration::from_millis(50));
    let fb_diag = frame.render();
    assert!(
        !bands(&fb_diag, ok, 0, HEIGHT).is_empty(),
        "set_diagnostics must reveal the RX counter row (diagnostics builds only)"
    );
}
