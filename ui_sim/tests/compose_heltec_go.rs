// SPDX-License-Identifier: GPL-3.0-only
//! Host-side proof for the Heltec Compose screen's **GO key**: the sequence
//! that broke, and the enabled/disabled convention it now shares with the
//! T-Deck's Send pill.
//!
//! # The bug this file pins
//!
//! The composition used to set a `sent` latch inside the GO `enter` handler,
//! *before* Rust's empty-draft gate (`compose_return_should_send`) ran, and
//! nothing ever cleared it (`ComposeScreenUi` exposes no `set_sent`/reset; the
//! latch was per screen instance and the screen outlives the send by the
//! ~450 ms deferred Compose → MessageView navigation). An empty or
//! whitespace-only GO tap therefore spent the instance's one send, and the
//! `if (!root.sent)` gate then swallowed every later GO — type a real message
//! afterwards and it could never be sent. The old test only asserted that an
//! empty GO *emits* the callback, which is exactly why it passed while the
//! retry sequence was dead.
//!
//! # The invariant this file enforces
//!
//! **The send affordance's enabled state is a pure function of the draft, not
//! of interaction history.** GO is armed (gold face, live touch target) iff
//! `draft != ""` — the T-Deck Send pill's own `enabled: draft != ""`
//! convention — and the sole history input to the send decision is
//! `firmware_core::ui::compose::ComposeSendLatch`, which only an *accepted*
//! (non-whitespace) send spends. So an empty or whitespace-only GO is a total
//! no-op: no send, no navigation, and no latch.
//!
//! # Why the assertions are trustworthy
//!
//! The rig (`ui_sim::compose_heltec_promo`) is bound to the firmware markup by
//! `xtask verify-screen-markup-drift`, and its drain stage calls the *real*
//! pure decisions `UiRuntime::handle_osk_key` calls: `osk_key_action` to
//! classify the queued payload and `ComposeSendLatch` for the Return arm. So
//! "did this tap send?" here is the firmware's transition, not a test-local
//! paraphrase of it.
//!
//! One test function per file: Slint allows exactly one `Platform` per
//! process, and `cargo test` runs one binary's tests in a single process (see
//! `compose_heltec_osk.rs`'s module doc for the same constraint).

use slint::platform::software_renderer::Rgb565Pixel;
use ui_sim::compose_heltec_promo::{
    cell_x, cell_x_row2, modifier_x, return_x, row_y, ComposeHeltecPromoFrame, KEYBOARD_TOP,
    ROW_HEIGHT, WIDTH,
};

/// RGB565 for `Theme.surface-raised` (#1e2a38) — the idle/unarmed key face.
const SURFACE_RAISED_RGB565: u16 = 0x1947;
/// RGB565 for `Theme.star-gold` (#ffd66b) — the GO key's armed face.
const STAR_GOLD_RGB565: u16 = 0xFEAD;

/// The GO key's cell: `x: 320px - 64px`, row 4 of the 4 x 39 px sheet.
const GO_CELL_X: u32 = 256;
const GO_CELL_W: u32 = 64;
const GO_CELL_Y: u32 = KEYBOARD_TOP as u32 + 3 * ROW_HEIGHT as u32;
const GO_CELL_H: u32 = ROW_HEIGHT as u32;

/// The DEL key's centre (48 px wide, right end of row 3), and a row-2 letter.
fn del_x() -> f32 {
    modifier_x(320.0 - 48.0)
}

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

/// (`surface-raised`, `star-gold`) pixel counts inside the GO key's cell.
fn go_cell(fb: &[Rgb565Pixel]) -> (usize, usize) {
    (
        count_colour(
            fb,
            GO_CELL_X,
            GO_CELL_Y,
            GO_CELL_W,
            GO_CELL_H,
            SURFACE_RAISED_RGB565,
        ),
        count_colour(
            fb,
            GO_CELL_X,
            GO_CELL_Y,
            GO_CELL_W,
            GO_CELL_H,
            STAR_GOLD_RGB565,
        ),
    )
}

/// A GO cell's face is ~62x37 px; "armed" and "idle" are the only two states,
/// so a gross threshold separates them without pinning antialiasing.
const FACE: usize = 400;

#[test]
fn empty_go_then_type_then_go_sends_and_the_affordance_tracks_the_draft() {
    let frame = ComposeHeltecPromoFrame::new();
    frame.set_to_name("Alice");
    frame.set_draft("");
    assert_eq!(frame.sends(), 0, "no send before any tap");

    // ── 1. Empty draft: GO is disabled, visually AND behaviourally ─────────
    //
    // The T-Deck Send pill's convention (`enabled: draft != ""`, idle
    // `surface-raised` face, secondary label): with nothing to send there is
    // no send affordance, so the tap cannot even reach the screen.
    let (raised, gold) = go_cell(&frame.render());
    assert!(
        raised > FACE,
        "an empty draft must render GO as the idle surface-raised face (saw {raised} px)"
    );
    assert_eq!(
        gold, 0,
        "an empty draft must not show the armed star-gold face"
    );
    assert_eq!(frame.go_emissions(), 0, "no GO tap yet");
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.go_emissions(),
        0,
        "GO on an empty draft is disabled — the tap must not even emit the callback \
         (no callback, no send, no pressed feedback), exactly like the T-Deck Send pill's \
         `enabled: draft != \"\"`"
    );
    assert_eq!(
        frame.sends(),
        0,
        "GO on an empty draft is disabled: no callback, no send"
    );
    assert!(
        !frame.send_latch_spent(),
        "an empty GO tap must not spend the Compose instance's send budget"
    );

    // ── 2. Whitespace-only draft: still no send, still no latch ────────────
    //
    // `draft != ""` is the pill's exact armed rule, so a draft of spaces
    // *looks* armed (the markup cannot see a trimmed draft — by design, that
    // decision is the shared Return gate's). The tap is a total no-op, and
    // crucially leaves the budget unspent: this is the half of the bug that
    // used to brick GO for the rest of the screen.
    frame.set_draft("   ");
    let (_, gold) = go_cell(&frame.render());
    assert!(
        gold > FACE,
        "a whitespace-only draft is non-empty: GO shows the armed face, exactly as the Send pill does"
    );
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.go_emissions(),
        1,
        "a whitespace-only draft leaves GO armed, so the tap DOES emit — and is then \
         refused by the shared Return gate, not by the affordance"
    );
    assert_eq!(
        frame.sends(),
        0,
        "whitespace-only GO must not send (the shared Return trim gate)"
    );
    assert!(
        !frame.send_latch_spent(),
        "whitespace-only GO must not spend the Compose instance's send budget"
    );

    // ── 3. THE REGRESSION: empty GO -> type -> GO must send ────────────────
    //
    // Clear the spaces the way a user would (select-all, DEL), then type "hi"
    // with real key taps through the real `TextInput`, then tap GO. Before
    // the fix the two no-op taps above had latched `sent`, so this tap was
    // swallowed and `sends` stayed 0 forever (`if (!root.sent)`).
    frame.select_all();
    frame.tap(del_x(), row_y(2));
    assert_eq!(frame.get_draft(), "", "select-all + DEL clears the draft");
    frame.tap(cell_x_row2(5), row_y(1)); // h
    frame.tap(cell_x(7), row_y(0)); // i (letters row 1)
    assert_eq!(frame.get_draft(), "hi");
    let (_, gold) = go_cell(&frame.render());
    assert!(gold > FACE, "typing a real draft arms GO");
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.sends(),
        1,
        "empty GO -> whitespace GO -> type -> GO MUST send: the GO-latch bug \
         swallowed exactly this tap"
    );
    assert!(
        frame.send_latch_spent(),
        "an accepted send spends the instance's send budget"
    );

    // ── 4. The 450 ms deferred-navigation guard is preserved ───────────────
    //
    // The Compose screen stays live for ~450 ms after the send (the deferred
    // Compose -> MessageView navigation), so a second tap in that window must
    // not queue a duplicate. This is the one-send-per-instance rule the T-Deck
    // Send pill enforces with `sent`, and it is the reason the latch exists at
    // all — the fix removed its *over-broad* trigger, not the guard.
    //
    // Deliberately still ARMED here (the gold face is `draft != ""`, and the
    // draft is still "hi"): disabling it until the screen swaps would make the
    // affordance depend on interaction history, which is the invariant this
    // fix restores. The T-Deck pill greys out in this window because its
    // `sent` lives in the markup; here the same rule is enforced one layer
    // down, on the send decision, so the key stays lit but inert for the last
    // ~450 ms of the screen's life.
    assert!(
        go_cell(&frame.render()).1 > FACE,
        "the armed face stays draft-derived during the deferred-navigation window"
    );
    frame.tap(return_x(), row_y(3));
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.sends(),
        1,
        "a re-tap inside the deferred-navigation window must not queue a second send"
    );
    // Editing the still-live draft does not re-arm it either: the budget is
    // per Compose instance, exactly like `sent` on the T-Deck ("never reset
    // back to false because this screen is always freshly constructed on the
    // next navigate_to_compose").
    frame.tap(cell_x_row2(0), row_y(1)); // a
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.sends(),
        1,
        "editing the draft inside the deferred window must not re-arm the send budget"
    );

    // ── 5. A fresh Compose instance re-arms the budget ─────────────────────
    //
    // `UiRuntime::navigate_to_compose` calls `ComposeSendLatch::reset()` for
    // the new screen, the same lifecycle as the T-Deck's `sent: false` on a
    // newly constructed `ComposeScreenUi`. (One Slint `Platform` per process
    // means the rig reuses the markup; `new_compose_instance` resets exactly
    // what the firmware's navigation resets.)
    frame.new_compose_instance();
    assert!(!frame.send_latch_spent());
    frame.set_draft("x");
    frame.tap(return_x(), row_y(3));
    assert_eq!(frame.sends(), 2, "a new Compose instance may send once");
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.sends(),
        2,
        "GO after a successful send behaves like the T-Deck's latched Send pill: inert for the \
         rest of the instance"
    );

    // ── 6. The enabled state tracks the draft through edit/delete/selection ─
    frame.new_compose_instance();
    frame.set_draft("ab");
    frame.move_cursor_to_end();
    assert!(
        go_cell(&frame.render()).1 > FACE,
        "a non-empty draft arms GO"
    );

    frame.tap(del_x(), row_y(2)); // delete 'b'
    assert_eq!(frame.get_draft(), "a");
    assert!(
        go_cell(&frame.render()).1 > FACE,
        "GO stays armed while the draft still has content"
    );

    frame.tap(del_x(), row_y(2)); // delete 'a' -> empty
    assert_eq!(frame.get_draft(), "");
    assert_eq!(
        go_cell(&frame.render()).1,
        0,
        "deleting the draft to empty must grey GO out (the same face the T-Deck pill takes)"
    );
    let emissions = frame.go_emissions();
    frame.tap(return_x(), row_y(3));
    assert_eq!(
        frame.go_emissions(),
        emissions,
        "a greyed-out GO does not even emit — disabled, not merely re-tinted"
    );
    assert_eq!(
        frame.sends(),
        2,
        "a greyed-out GO sends nothing — disabled, not merely re-tinted"
    );

    frame.tap(cell_x_row2(0), row_y(1)); // a
    assert!(
        go_cell(&frame.render()).1 > FACE,
        "typing after a delete-to-empty re-arms GO (no interaction history is consulted)"
    );
    frame.tap(return_x(), row_y(3));
    assert_eq!(frame.sends(), 3, "the re-armed GO sends");

    // Selection edits: a live selection still leaves a non-empty draft, so GO
    // stays armed; replacing the selection keeps it armed; deleting the
    // selection to empty greys it out again.
    frame.new_compose_instance();
    frame.set_draft("hello");
    frame.select_all();
    assert!(
        go_cell(&frame.render()).1 > FACE,
        "a selection over a non-empty draft leaves GO armed"
    );
    frame.tap(cell_x_row2(0), row_y(1)); // 'a' replaces the selection
    assert_eq!(frame.get_draft(), "a");
    assert!(go_cell(&frame.render()).1 > FACE);
    frame.select_all();
    frame.tap(del_x(), row_y(2)); // DEL removes the whole selection
    assert_eq!(frame.get_draft(), "");
    assert_eq!(
        go_cell(&frame.render()).1,
        0,
        "deleting the selection to empty greys GO out"
    );
    frame.tap(return_x(), row_y(3));
    assert_eq!(frame.sends(), 3, "no send from a greyed-out GO");
}
