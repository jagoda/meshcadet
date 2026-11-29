// SPDX-License-Identifier: GPL-3.0-only
//! The display line-flush window — pure geometry for `Display::set_pixels`.
//!
//! ADR-0018 D5 moves `firmware/src/ui/display.rs`'s flush path from
//! `embedded_graphics`' `DrawTarget::fill_contiguous` to
//! `mipidsi::Display::set_pixels`. The reason is that `set_orientation`
//! updates the driver's own `madctl` copy and writes MADCTL, nothing else
//! (`mipidsi-0.8.0/src/lib.rs:174-180`): `OriginDimensions::size()` keeps
//! returning the BUILD-TIME `options.display_size()`
//! (`mipidsi-0.8.0/src/graphics.rs:123-126`) and `orientation()` keeps
//! returning the builder's `options.orientation`
//! (`mipidsi-0.8.0/src/lib.rs:159-161`). `fill_contiguous` intersects the
//! requested area with that stale box (`graphics.rs:49-72`), so once the
//! logical frame changes at runtime it silently drops pixels.
//!
//! `set_pixels` (`lib.rs:225-240`) is `set_address_window` plus
//! `write_pixels` and performs **no** display-size clipping at all. That is
//! the trade this module exists to make safe: an out-of-frame window is
//! written rather than quietly clipped, so the window computed here is the
//! only thing keeping a flush inside the frame. `firmware/src/ui/display.rs`
//! also contains a `debug_assert!(window.is_in_frame(..))`, but that assertion
//! is documentation, not enforcement: no firmware profile evaluates it
//! (`firmware/Cargo.toml` disables `debug-assertions` in `[profile.dev]` for
//! image size, and release never enables them). The property the assertion
//! names — every dirty span a frame can produce maps to a window inside that
//! frame — is enforced by this module's exhaustive host test
//! (`cargo test -p firmware-core`). See
//! `docs/adr/0018-heltec-ui-orientation.md` §"Evidence and reproducibility"
//! for why a host-side wire-traffic recorder was declined in favour of these
//! tests.
//!
//! Nothing here is panel-specific: the frame is passed in, so the same
//! function serves the T-Deck and the Heltec kit today (both `Deg90`, both
//! 320x240) and whichever frames the ADR's rotation leg adds later.

/// A `set_pixels` address window in logical-frame coordinates, **inclusive of
/// both corners** — the exact `(sx, sy, ex, ey)` tuple
/// `mipidsi::Display::set_pixels` takes.
///
/// Inclusive, not half-open, because that is the driver's own convention:
/// `set_pixels` streams `sx..=ex` by `sy..=ey` (it hands the four numbers
/// straight to `SetColumnAddress` / `SetPageAddress`, `lib.rs:298-316`). The
/// one-pixel off-by-one this invites is the reason [`Self::is_in_frame`] is
/// defined against `frame - 1` rather than `frame`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlushWindow {
    /// First column addressed (0-based).
    pub sx: u16,
    /// First row addressed (0-based, top = 0).
    pub sy: u16,
    /// **Last** column addressed (inclusive).
    pub ex: u16,
    /// **Last** row addressed (inclusive).
    pub ey: u16,
}

impl FlushWindow {
    /// `true` when every corner lies inside a `frame_w` x `frame_h` logical
    /// frame.
    ///
    /// This is the predicate the firmware's `debug_assert!` names; the
    /// assertion itself is inert in firmware builds, so this function and its
    /// host tests are the enforcement. It rejects, deliberately: an inverted
    /// window (`ex < sx`), a window whose `ex`/`ey` is exactly
    /// `frame_w`/`frame_h` (the inclusive-bounds off-by-one — one pixel past
    /// the edge), and any window on a zero-sized frame.
    pub const fn is_in_frame(&self, frame_w: u16, frame_h: u16) -> bool {
        self.sx <= self.ex && self.sy <= self.ey && self.ex < frame_w && self.ey < frame_h
    }

    /// Number of pixels the window covers, i.e. how many colors `set_pixels`
    /// consumes from its iterator.
    pub const fn pixel_count(&self) -> u32 {
        (self.ex - self.sx + 1) as u32 * (self.ey - self.sy + 1) as u32
    }

    /// Bytes this window streams over SPI at RGB565 (2 B/pixel). Used to pin
    /// Test B's "same 640 B line" claim.
    pub const fn rgb565_bytes(&self) -> u32 {
        self.pixel_count() * 2
    }
}

/// Every address window needed to fill the WHOLE active frame, one per
/// scanline, top to bottom.
///
/// This is the `set_pixels` equivalent of `DrawTarget::clear`: the Heltec's
/// sleep transition fills GRAM with black so the first blink after a sleep
/// reveals black rather than a stale UI frame. It must drive that fill through
/// the active frame (`HeltecDisplay::frame_size`), not `mipidsi`'s
/// `bounding_box()` — `set_orientation` leaves that box at the BUILD-TIME
/// orientation, so on a rotated panel `clear()` addresses the wrong window
/// (ADR-0018 D5's stale-box trap).
///
/// One window per line keeps the fill on the same non-clipping `set_pixels`
/// path as every other flush; no `fill_contiguous` intersection can silently
/// drop columns. An empty frame yields no windows.
pub fn full_frame_line_windows(frame: (u16, u16)) -> impl Iterator<Item = FlushWindow> {
    (0..frame.1).filter_map(move |line_y| line_window(frame, line_y, 0, frame.0))
}

/// The `set_pixels` window for one dirty horizontal strip of `frame`.
///
/// `frame` is the **active** logical `(width, height)` in pixels — post-
/// rotation, the same geometry Slint lays out against and the same box the
/// firmware's inert `debug_assert!` names.
///
/// `line_y` is the scanline (0-based, top = 0), `x_start` the leftmost dirty
/// column, `len` the dirty width in pixels — exactly the three facts the Slint
/// `LineBufferProvider` callback (`firmware/src/ui/platform.rs::
/// process_line`) already has, plus the frame.
///
/// # `None` means "nothing to address"
///
/// An empty span (`len == 0`) has no window: an inclusive one-pixel-tall
/// window cannot be zero pixels wide without `ex` preceding `sx`. `None` is
/// the same no-op the pre-migration path took — an empty area's intersection
/// with the bounding box has no `bottom_right`, so `fill_contiguous` returned
/// `Ok(())` having written nothing (`mipidsi-0.8.0/src/graphics.rs:53-57`).
/// A degenerate frame (zero pixels on either axis) is `None` for the same
/// reason: no window can be legal against a box with no pixels in it, so
/// there is no addressable window to return.
///
/// The `frame` argument is otherwise used only by the caller-side
/// [`FlushWindow::is_in_frame`] check: computing the window needs the span
/// alone, and it is deliberately the *frame* rather than the pre-migration
/// driver's `bounding_box()` that travels with it, because that stale box is
/// the bug (module doc).
///
/// # Out-of-frame spans are reported, never clamped
///
/// A span running past the frame's right edge (or a `line_y` below its last
/// row) is returned as-is so [`FlushWindow::is_in_frame`] can report it. It is
/// deliberately not clamped and not dropped: silent clipping _is_ the
/// pre-migration defect, and an out-of-frame window after this migration is a
/// bug in the caller's geometry, not a pixel to be discarded quietly. `ex` is
/// computed with `saturating_add`, so an absurd `len` yields a window that is
/// simply out of frame rather than a wrapped one that looks legal.
pub const fn line_window(
    frame: (u16, u16),
    line_y: u16,
    x_start: u16,
    len: u16,
) -> Option<FlushWindow> {
    if len == 0 || frame.0 == 0 || frame.1 == 0 {
        return None;
    }
    Some(FlushWindow {
        sx: x_start,
        sy: line_y,
        // Inclusive: a `len`-wide span ending at `x_start + len - 1`.
        ex: x_start.saturating_add(len - 1),
        ey: line_y,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The T-Deck's and the Heltec kit's shared logical frame: 240x320 native
    /// rotated `Deg90` (`firmware_core::board::{T_DECK_PLUS_PANEL,
    /// HELTEC_V4_TFT_KIT_PANEL}`), i.e. what `DISPLAY_WIDTH`/`DISPLAY_HEIGHT`
    /// resolve to in `firmware/src/ui/display.rs`.
    const FRAME: (u16, u16) = (320, 240);

    // ── Test A — the window is inside the frame ────────────────────────────

    /// Test A, the property the firmware's `debug_assert!` names and this test
    /// enforces: for EVERY dirty span a 320x240 frame can produce, the
    /// computed window lies inside that frame, and it names exactly the
    /// requested pixels.
    ///
    /// Exhaustive rather than sampled: 240 rows x 320 columns x every width
    /// that fits (12.3 M spans) is cheap on a host, and it is the only way to
    /// be sure that "always inside" includes the edges rather than the middle.
    #[test]
    fn every_dirty_span_of_a_320x240_frame_maps_inside_it() {
        for y in 0..FRAME.1 {
            for x_start in 0..FRAME.0 {
                for len in 1..=(FRAME.0 - x_start) {
                    let window = line_window(FRAME, y, x_start, len)
                        .expect("a non-empty span always has a window");
                    assert!(
                        window.is_in_frame(FRAME.0, FRAME.1),
                        "span y={y} x={x_start} len={len} produced out-of-frame window {window:?}"
                    );
                    assert_eq!(
                        window,
                        FlushWindow {
                            sx: x_start,
                            sy: y,
                            ex: x_start + len - 1,
                            ey: y,
                        },
                        "span y={y} x={x_start} len={len} must address exactly its own pixels"
                    );
                    assert_eq!(window.pixel_count(), u32::from(len));
                }
            }
        }
    }

    /// Degenerate case 1: a zero-width span has no window at all — not a
    /// window of width 0, and certainly not an out-of-frame one.
    #[test]
    fn zero_width_span_has_no_window_at_any_position() {
        for y in 0..FRAME.1 {
            for x_start in 0..=FRAME.0 {
                assert_eq!(
                    line_window(FRAME, y, x_start, 0),
                    None,
                    "zero-width span at y={y} x={x_start} must flush nothing"
                );
            }
        }
        // Even a row past the bottom edge: the empty span short-circuits
        // before the frame is consulted, so this is still a clean "nothing
        // to do" rather than an out-of-frame window.
        assert_eq!(line_window(FRAME, FRAME.1, 0, 0), None);
    }

    /// Degenerate case 1b: a frame with no pixels on an axis cannot host a
    /// window, so a non-empty span against it is "nothing to address" rather
    /// than a window [`FlushWindow::is_in_frame`] would have to reject.
    #[test]
    fn degenerate_frame_has_no_window() {
        for frame in [(0u16, 240u16), (320, 0), (0, 0)] {
            assert_eq!(line_window(frame, 0, 0, 1), None, "frame {frame:?}");
            assert_eq!(line_window(frame, 0, 0, 320), None, "frame {frame:?}");
        }
    }

    /// Degenerate case 2: the full-width span, on every row, covers the row
    /// and only the row.
    #[test]
    fn full_width_span_covers_exactly_its_row() {
        for y in 0..FRAME.1 {
            let window = line_window(FRAME, y, 0, FRAME.0).expect("full-width span has a window");
            assert_eq!(
                window,
                FlushWindow {
                    sx: 0,
                    sy: y,
                    ex: FRAME.0 - 1,
                    ey: y,
                }
            );
            assert!(window.is_in_frame(FRAME.0, FRAME.1));
        }
    }

    /// The Heltec sleep fill must cover the ACTIVE frame, not the panel
    /// profile's stale boot frame. On the Heltec the frame is portrait
    /// (240x320) at sleep time while `mipidsi`'s `bounding_box()` still
    /// reports the build-time Deg90 landscape box (320x240) — the exact
    /// wrong-window bug `clear()` had.
    #[test]
    fn full_frame_fill_uses_the_active_frame_not_the_stale_boot_frame() {
        let active = (240u16, 320u16); // Heltec portrait, what self.frame_size holds
        let stale = (320u16, 240u16); // mipidsi's build-time Deg90 bounding_box

        let windows: Vec<FlushWindow> = full_frame_line_windows(active).collect();
        assert_eq!(
            windows.len(),
            usize::from(active.1),
            "one window per active-frame scanline (320 portrait rows)"
        );
        for (y, window) in windows.iter().enumerate() {
            assert_eq!(
                *window,
                FlushWindow {
                    sx: 0,
                    sy: y as u16,
                    ex: active.0 - 1,
                    ey: y as u16,
                },
                "row {y} must address the full 240-pixel active-frame width"
            );
            assert!(
                window.is_in_frame(active.0, active.1),
                "row {y} window {window:?} must be inside the active 240x320 frame"
            );
            // The same row on the stale box either addresses only 240 of the
            // 320 columns or, past row 239, is not even in that box.
            let stale_window = line_window(stale, y as u16, 0, active.0)
                .expect("non-empty span on a non-empty frame");
            if y < usize::from(stale.1) {
                assert!(stale_window.is_in_frame(stale.0, stale.1));
                assert_eq!(stale_window.ex, active.0 - 1);
                assert!(
                    stale_window.ex < stale.0 - 1,
                    "the stale 320x240 box would leave 80 columns of a portrait row unfilled"
                );
            } else {
                assert!(
                    !stale_window.is_in_frame(stale.0, stale.1),
                    "the stale 320x240 box has no row {y}; filling against it would write \
                     outside the box"
                );
            }
        }

        // A degenerate frame has nothing to fill, not a zero-sized window.
        assert_eq!(full_frame_line_windows((0, 320)).count(), 0);
        assert_eq!(full_frame_line_windows((240, 0)).count(), 0);
    }

    /// Degenerate case 3: the off-by-one positions at both edges — the exact
    /// pixels where an inclusive window is easiest to get wrong.
    #[test]
    fn off_by_one_spans_at_both_edges_stay_in_frame() {
        // Leftmost pixel, and the leftmost two.
        assert_eq!(
            line_window(FRAME, 0, 0, 1),
            Some(FlushWindow {
                sx: 0,
                sy: 0,
                ex: 0,
                ey: 0
            })
        );
        assert_eq!(
            line_window(FRAME, 0, 0, 2),
            Some(FlushWindow {
                sx: 0,
                sy: 0,
                ex: 1,
                ey: 0
            })
        );
        // Rightmost pixel, and the rightmost two: `ex` lands exactly on
        // `frame_w - 1`, the largest legal inclusive column.
        let last = FRAME.0 - 1;
        assert_eq!(
            line_window(FRAME, 0, last, 1),
            Some(FlushWindow {
                sx: last,
                sy: 0,
                ex: last,
                ey: 0
            })
        );
        assert_eq!(
            line_window(FRAME, 0, last - 1, 2),
            Some(FlushWindow {
                sx: last - 1,
                sy: 0,
                ex: last,
                ey: 0
            })
        );
        // Bottom row.
        let bottom = FRAME.1 - 1;
        assert_eq!(
            line_window(FRAME, bottom, 0, FRAME.0),
            Some(FlushWindow {
                sx: 0,
                sy: bottom,
                ex: last,
                ey: bottom
            })
        );
        // `is_in_frame` rejects the inclusive-bounds off-by-one on both axes:
        // the row past the bottom, the column past the right edge, and a
        // width that overshoots by exactly one pixel.
        assert!(!FlushWindow {
            sx: 0,
            sy: FRAME.1,
            ex: last,
            ey: FRAME.1
        }
        .is_in_frame(FRAME.0, FRAME.1));
        assert!(!FlushWindow {
            sx: last + 1,
            sy: 0,
            ex: last + 1,
            ey: 0
        }
        .is_in_frame(FRAME.0, FRAME.1));
        assert!(!line_window(FRAME, 0, 0, FRAME.0 + 1)
            .expect("overshooting span still returns its window")
            .is_in_frame(FRAME.0, FRAME.1));
    }

    /// The negative control that gives [`FlushWindow::is_in_frame`] teeth: an
    /// out-of-frame span is reported, not clamped into frame. Without this,
    /// Test A above would pass just as happily against a function that
    /// clamped (the pre-migration behaviour) or one that returned a constant.
    #[test]
    fn out_of_frame_spans_are_reported_not_clamped() {
        // Starts inside, runs past the right edge: `ex` is NOT clipped back.
        let overshoot = line_window(FRAME, 0, FRAME.0 - 10, 11).expect("non-empty span");
        assert_eq!(overshoot.ex, FRAME.0);
        assert!(!overshoot.is_in_frame(FRAME.0, FRAME.1));

        // Entirely below the frame (the landscape->portrait trap row).
        let below = line_window(FRAME, FRAME.1, 0, FRAME.0).expect("non-empty span");
        assert_eq!(below.sy, FRAME.1);
        assert_eq!(below.ey, FRAME.1);
        assert!(!below.is_in_frame(FRAME.0, FRAME.1));

        // A `len` too large for the frame saturates rather than wrapping into
        // a window that would look legal.
        let absurd = line_window(FRAME, 0, 0, u16::MAX).expect("non-empty span");
        assert_eq!(absurd.ex, u16::MAX - 1);
        assert!(!absurd.is_in_frame(FRAME.0, FRAME.1));

        // An inverted window is rejected too (not a shape `line_window` can
        // produce, but the predicate guards a hand-built one).
        assert!(!FlushWindow {
            sx: 5,
            sy: 0,
            ex: 4,
            ey: 0
        }
        .is_in_frame(FRAME.0, FRAME.1));
    }

    // ── Test B — Deg90 equivalence with the pre-migration path ─────────────

    /// The window the PRE-MIGRATION flush path produced, re-derived from the
    /// old call's inputs rather than copied from [`line_window`].
    ///
    /// The old code was
    ///
    /// ```ignore
    /// let area = Rectangle::new(Point::new(x_start, line_y), Size::new(len, 1));
    /// display.fill_contiguous(&area, pixels)
    /// ```
    ///
    /// and `fill_contiguous` (`mipidsi-0.8.0/src/graphics.rs:49-72`) does:
    /// intersect the half-open area with the driver's `bounding_box()`, return
    /// having written nothing if the intersection is empty (`:53-57`), and
    /// otherwise convert the intersection's corners to an INCLUSIVE `(sx, sy,
    /// ex, ey)` and call `set_pixels` with it (`:59-72`). On an **unswitched**
    /// `Deg90` display the bounding box is `(0, 0, 320, 240)` — the
    /// builder's `(240, 320)` native size with
    /// `ModelOptions::display_size()` swapping it for a vertical rotation
    /// (`mipidsi-0.8.0/src/options.rs:56-61`) — so a span inside the frame is
    /// fully contained, `&intersection == area` holds, and the window is
    /// exactly the area's own inclusive corners, with the same `len` colors
    /// taken from the same iterator.
    ///
    /// Asserting the containment instead of skipping: the comparison below is
    /// only meaningful on the branch the driver actually took. Returns `None`
    /// for an empty intersection (the write-nothing case).
    fn fill_contiguous_window(
        frame: (u16, u16),
        line_y: u16,
        x_start: u16,
        len: u16,
    ) -> Option<FlushWindow> {
        // The requested area, in half-open coordinates: `Rectangle::new`
        // stores a top-left point and a size.
        let (ax0, ay0) = (u32::from(x_start), u32::from(line_y));
        let (ax1, ay1) = (ax0 + u32::from(len), ay0 + 1);

        // `intersection(&Rectangle::new(Point::zero(), Size::new(320, 240)))`.
        let (ix0, iy0) = (ax0, ay0);
        let ix1 = ax1.min(u32::from(frame.0));
        let iy1 = ay1.min(u32::from(frame.1));
        if ix0 >= ix1 || iy0 >= iy1 {
            // Empty intersection: the driver returns Ok(()) having sent
            // nothing. (This is the stale-box trap, not a normal path.)
            return None;
        }
        assert_eq!(
            (ix0, iy0, ix1, iy1),
            (ax0, ay0, ax1, ay1),
            "the area must be fully contained for the unclipped branch this \
             test compares against"
        );

        // `bottom_right()` is the last covered pixel, i.e. `exclusive - 1`.
        Some(FlushWindow {
            sx: ix0 as u16,
            sy: iy0 as u16,
            ex: (ix1 - 1) as u16,
            ey: (iy1 - 1) as u16,
        })
    }

    /// Test B — the unswitched `Deg90` full-width line: the window
    /// `set_pixels` now receives is byte-for-byte the window
    /// `fill_contiguous` produced before the change (columns 0..=319, rows
    /// y..=y on a 320x240 frame — the ADR's "same address window, same 640 B
    /// line").
    #[test]
    fn deg90_full_width_line_window_equals_the_old_fill_contiguous_window() {
        for y in 0..FRAME.1 {
            let old = fill_contiguous_window(FRAME, y, 0, FRAME.0)
                .expect("a full-width line is fully contained");
            let new = line_window(FRAME, y, 0, FRAME.0).expect("a full-width line has a window");

            assert_eq!(
                new, old,
                "row {y}: set_pixels must address exactly the window \
                 fill_contiguous did before the migration"
            );
            // Spelled out as data too, so the assertion is readable without
            // re-deriving the driver's arithmetic in your head.
            assert_eq!(
                new,
                FlushWindow {
                    sx: 0,
                    sy: y,
                    ex: 319,
                    ey: y,
                },
                "row {y}: expected cols 0..=319, rows y..=y"
            );
            // 320 px of RGB565 = the 640 B line the ADR measured.
            assert_eq!(new.rgb565_bytes(), 640);
            assert_eq!(new.pixel_count(), 320);
        }
    }

    /// Test B, the rest of the frame: every OTHER span that was fully
    /// contained (partial dirty ranges — an incremental redraw flushes one)
    /// must also be unchanged, not just the full-width line. Video-identical
    /// for the T-Deck means every line it flushes, not just the widest one.
    #[test]
    fn deg90_partial_spans_match_the_old_fill_contiguous_window_too() {
        // Edge and mid-frame dirty ranges a real `process_line` produces.
        let spans: &[(u16, u16)] = &[
            (0, 1),
            (0, 2),
            (0, 320),
            (1, 318),
            (37, 196),
            (318, 2),
            (319, 1),
        ];
        for &(x_start, len) in spans {
            for y in [0u16, 1, 119, 238, 239] {
                let old = fill_contiguous_window(FRAME, y, x_start, len)
                    .expect("in-frame span is fully contained");
                let new = line_window(FRAME, y, x_start, len).expect("non-empty span");
                assert_eq!(
                    new, old,
                    "span y={y} x={x_start} len={len} changed window under the migration"
                );
                assert!(new.is_in_frame(FRAME.0, FRAME.1));
            }
        }
    }

    /// Both panels' profiles are `Deg90` on the same native geometry, so the
    /// frame these tests pin is the frame both boards actually flush. If a
    /// profile ever rotates, this fails here rather than at the glass.
    #[test]
    fn both_shipped_panels_share_the_tested_frame() {
        use crate::board::{PanelRotation, HELTEC_V4_TFT_KIT_PANEL, T_DECK_PLUS_PANEL};

        for panel in [T_DECK_PLUS_PANEL, HELTEC_V4_TFT_KIT_PANEL] {
            assert_eq!(panel.rotation, PanelRotation::Deg90);
            assert_eq!(panel.logical_size(), FRAME);
            // The other half of the firmware-side compile-time assert: with a
            // non-zero display offset `set_address_window` would translate the
            // window we compute, and the frame this module validates against
            // would no longer be the one the pixels land in.
            assert_eq!((panel.offset_x, panel.offset_y), (0, 0));
        }
    }
}
