// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig producing the promotional landing-page screenshot
//! of the message-view screen (`site/index.html`'s screenshots gallery).
//!
//! Same rationale as `contact_list_promo.rs`'s module doc: `firmware/src/ui/
//! screens/message_view.rs` cannot itself be compiled on the host (the
//! `firmware` crate cross-compiles for `xtensa-esp32s3-espidf` only), so
//! this module copies `MessageViewScreenUi`'s markup VERBATIM in full —
//! the header, the Write button — because the deliverable is
//! a promotional screenshot of the REAL screen, not a narrow proof of one
//! mechanism. The bubbles themselves are not copied: this rig imports the
//! shared `MessageBubble` component from
//! `firmware/src/ui/message_bubble.slint`, the same file `message_view.rs`
//! imports, and the header band is the shared `StatusBar` from
//! `firmware/src/ui/status_bar.slint` (the same file the real screen
//! composes, which is why the header's `SignalMeter`/`BatteryIndicator`
//! placement can no longer diverge between the two). Imports the REAL
//! `theme.slint` / `motifs.slint` by relative path (not forked token values
//! or re-derived components).
//!
//! Seeded with a tasteful, OSS-appropriate sample conversation (space
//! theme, no PII, no internal vernacular) — see
//! `ui_sim/src/bin/message_view_promo_render.rs` for the actual seed data.
//!
//! Slint enforces a process-wide `Platform` singleton, so this module's
//! render entry point must never run in the same process as any other
//! `ui_sim` render rig.

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ModelRc, PhysicalSize, VecModel};

pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;

slint::slint! {
    import { Theme } from "../../firmware/src/ui/theme.slint";
    import { StatusBar } from "../../firmware/src/ui/status_bar.slint";
    import { MessageBubble } from "../../firmware/src/ui/message_bubble.slint";
    import { RocketOnSend, SpaceBackdrop } from "../../firmware/src/ui/motifs.slint";

    struct MessageEntry {
        text:           string,
        from_name:      string,
        time_str:       string,
        is_ours:        bool,
        // Tri-state delivery status: 0 = Pending (grey), 1 = Acked (blue),
        // 2 = Undelivered (red) — see `firmware_core::ui::message_view::
        // MessageItem::delivery_state`'s doc for why this crosses the Rust/
        // Slint boundary as a plain `int` rather than a Rust enum.
        delivery_state: int,
        mention_tier:   int,
    }

    // A single message row (bubble + ack + timestamp) is `MessageBubble`
    // from `ui/message_bubble.slint` — extracted so a portrait frame can
    // compose the SAME bubble with different gutters/type sizes instead of
    // forking this markup. Every dimension it needs defaults to the value
    // that used to be hard-coded here, so this screen still renders
    // byte-identically (proven by the `ui_sim` golden-framebuffer gate with
    // no golden update).

    export component MessageViewScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 320x240 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── One-shot screen-entry animation ──
        // `MessageViewScreen::new()` (`ui/mod.rs::navigate_to_message_view`)
        // constructs a FRESH `MessageViewScreenUi` every time the user
        // (re-)enters a thread, so this `init =>` fade-in fires exactly once
        // per visit — same mechanism as `contact_list.rs`'s `content_opacity`
        // (see that file's doc). `PropertyAnimation::iteration-count` defaults
        // to 1 (not infinite), so it plays once and holds its end state.
        in-out property <float> content_opacity: 0;
        animate content_opacity { duration: 200ms; easing: ease-out; }
        init => { content_opacity = 1; }

        // ── Comet-on-notify trigger ── Retriggerable one-shot, same `play`-property
        // contract as every other `motifs.slint` motion helper. Rust flips
        // this `false -> true` from `MessageViewScreen::set_messages` the
        // first time this thread's received-message count genuinely
        // increases while this screen instance is showing — see this file's
        // module doc, "Outer-space theme" section, for the full firing rule.
        // Deliberately never reset back to `false` from Rust within one
        // instance: `MessageViewScreen::new()` (`ui/mod.rs::
        // navigate_to_message_view`) builds a FRESH `MessageViewScreenUi`
        // every time the user (re-)enters a thread (same fact
        // `content_opacity` above already relies on), so the property's
        // declared `false` default IS the re-arm for the next visit.
        in-out property <bool> notify_trigger: false;

        // Drives the Write button's `RocketOnSend` one-shot (see module
        // doc's "Outer-space theme" section for why this fires from Write,
        // not a screen-local Send) — flipped `true` inline in the Write
        // button's own `clicked` handler below, and auto-reset back to
        // `false` by the sibling `Timer` once the fired-state animation has
        // settled (mirrors `compose.rs`'s identical reset Timer).
        in-out property <bool> rocket_trigger: false;

        in property <string>          contact_name;
        in property <[MessageEntry]>  messages;
        // Repeater signal-meter reading (ADR-0010): 0 = direct-only,
        // 1..=5 = bars. Pushed by `MessageViewScreen::set_signal_level`; see
        // `SignalMeter`'s embedding below.
        in property <int>             signal_level: 0;
        // Coarse battery-level bucket (`meshcadet-battery-soc-filtering` /
        // `meshcadet-battery-glanceable-indicator`): 0 = Unknown, 1 =
        // Charging, 2..=4 = Low/Partial/Full. Pushed by
        // `MessageViewScreen::set_battery_level`; see `BatteryIndicator`'s
        // embedding below.
        in property <int>             battery_level: 0;
        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`) — see
        // that module's doc for why this isn't a `SpaceBackdrop` default.

        callback back_pressed;
        callback compose_pressed;

        // Auto-reset for `rocket_trigger` — identical mechanism and duration
        // to `compose.rs`'s Send-button Timer (see that file's doc for the
        // "self-disabling one-shot" rationale): `running` tracks the trigger
        // itself, so arming it starts the timer and the instant it fires and
        // clears the trigger back to `false`, `running` follows it back down
        // — no separate "armed" bookkeeping needed.
        Timer {
            interval: 500ms;
            running: root.rocket_trigger;
            triggered => { root.rocket_trigger = false; }
        }

        // Pin the message list to the newest entry.  `flick.viewport-height`
        // auto-binds to the content VerticalLayout's min-height (Slint's
        // Flickable pass), so once messages/layout have settled this clamps
        // viewport-y to the bottom-most scroll offset.  Called from Rust right
        // after `set_messages()` — i.e. on every new-message arrival and on
        // view entry — so the newest message is always in view without
        // requiring a manual scroll.
        public function scroll_to_bottom() {
            flick.viewport-y = min(0px, flick.height - flick.viewport-height);
        }

        // Trackball roll: nudge the viewport by `delta_px` (positive = toward
        // the top/older messages, negative = toward the bottom/newer),
        // clamped to the same bounds `scroll_to_bottom` respects so a roll can
        // never scroll past either end of the thread.
        public function scroll_by(delta_px: int) {
            flick.viewport-y = max(
                min(0px, flick.height - flick.viewport-height),
                min(0px, flick.viewport-y + delta_px * 1px),
            );
        }

        // Full-window dim starfield backdrop — same z-bottom placement
        // `admin_menu.rs`'s `SpaceBackdrop` doc establishes, declared first
        // so it paints behind the header, the message list, and the
        // bottom Write-button bar below. The message list's `flick`
        // Flickable carries no fill of its own (only individual
        // `MessageBubble` rectangles paint), so the backdrop shows through
        // between bubbles and in the blank area below the last message; the
        // bottom bar's own background is switched to a translucent wash
        // (see that Rectangle below) so the backdrop shows behind AND below
        // the Write button too, by deliberate design. `source` comes from
        // `backdrop_image` above, not a component default — see
        // `backdrop_asset.rs`.
        SpaceBackdrop { source: @image-url("../../firmware/assets/space/starfield_full.png"); }

        VerticalLayout {
            // Screen-entry one-shot fade-in — see `content_opacity`'s doc above.
            opacity: content_opacity;

            // ── Header bar ──────────────────────────────────────────────────
            // Shared `StatusBar` (`ui/status_bar.slint`) — extracted so a
            // portrait frame can compose the same band with different
            // numbers instead of forking this markup. Every value below is
            // this screen's pre-extraction one, so the band renders
            // byte-identically; the band/edge-alignment/balancing-spacer
            // rationale that used to live in comments here (and the
            // `HeaderIconButton` component it fed) now lives in that
            // component's module doc.
            //
            // This screen's own choices: a 64px leading slab (widened in
            // lockstep with the 64px trailing balance spacer so the centred
            // title stays centred — every other band here is 44px), a
            // hover highlight that hugs the glyph rather than the whole
            // slab, and the notify comet. The
            // `SignalMeter`/`BatteryIndicator` pair lives inside the
            // trailing spacer's 64px column, pinned to its right edge,
            // which is where it already was.
            StatusBar {
                title: contact_name;
                back-width: 64px;
                trailing-width: 64px;
                // `message_view`'s chevron sits in a glyph-hugging box
                // (`HeaderIconButton`'s old `min(parent.width, icon_size +
                // 12px)`), not the full 64px slab — see that property's doc.
                back-highlight-width: 34px;
                back-highlight-fill: Theme.surface-raised;
                show-comet: true;
                comet-play: root.notify_trigger;
                signal-level: root.signal_level;
                battery-level: root.battery_level;
                back_pressed => { root.back_pressed(); }
            }

            // ── Message list ──────────────────────────────────────────────────
            flick := Flickable {
                vertical-stretch: 1.0;
                VerticalLayout {
                    padding: 4px;
                    for m[i] in messages : MessageBubble {
                        text:           m.text;
                        from_name:      m.from_name;
                        time_str:       m.time_str;
                        is_ours:        m.is_ours;
                        delivery_state: m.delivery_state;
                        mention_tier:   m.mention_tier;
                    }
                }
            }

            // ── Compose button ────────────────────────────────────────────────
            // Bar fill switched from opaque `Theme.bg-space` to the same
            // translucent `Theme.surface` wash `contact_list.rs`'s header
            // uses — so the full-window `SpaceBackdrop` above shows behind
            // AND below the "✏ Write" button, not just in the message list
            // above it. The button itself keeps its own opaque
            // `brand-signal`/`brand-signal-bright` pill fill, unchanged, so
            // tap-target contrast is unaffected.
            Rectangle {
                height: 40px;
                background: Theme.surface.with-alpha(0.55);

                // Top separator (per-side borders aren't a Slint property)
                Rectangle {
                    y: 0px;
                    height: 1px;
                    width: parent.width;
                    background: Theme.surface-raised;
                }

                HorizontalLayout {
                    alignment: center;
                    padding: 6px;

                    Rectangle {
                        width: 120px;
                        height: 28px;
                        background: write_touch.has-hover ? Theme.brand-signal-bright : Theme.brand-signal;
                        animate background { duration: 120ms; easing: ease-out; }
                        border-radius: 14px;
                        Text {
                            text: "✏ Write";
                            font-size: Theme.size-body;
                            font-weight: 600;
                            color: Theme.bg-space;
                            horizontal-alignment: center;
                            vertical-alignment: center;
                        }
                        write_touch := TouchArea {
                            width: parent.width;
                            height: parent.height;
                            clicked => {
                                root.compose_pressed();
                                root.rocket_trigger = true;
                            }
                        }

                        // Floats above the button on its own explicit x/y —
                        // does not perturb this Rectangle's fixed 120x28 size
                        // or the action bar's HorizontalLayout flow (mirrors
                        // `compose.rs`'s identical Send-button placement).
                        RocketOnSend {
                            x: parent.width / 2 - self.width / 2;
                            y: -20px;
                            play: root.rocket_trigger;
                        }
                    }
                }
            }
        }
    }
}

/// One seeded message bubble for the promo screenshot.
///
/// `delivery_state` is the real screen's own tri-state contract: 0 =
/// Pending (grey), 1 = Acked (blue), 2 = Undelivered (red) — see
/// `MessageEntry`'s doc in the markup above / `message_view.rs`'s
/// `MessageEntry.delivery_state`. Exposed here as the real `i32`, not a
/// `bool acked` seed knob (an earlier version of this rig had only
/// `acked: bool`, which meant the Undelivered state was structurally
/// unreachable through this API even after the SLINT property itself was
/// widened to tri-state) — see
/// `ui_sim/tests/message_view_promo_undelivered_state.rs` for the
/// regression guard this closes.
pub struct PromoMessage {
    pub text: &'static str,
    pub from_name: &'static str,
    pub time_str: &'static str,
    pub is_ours: bool,
    pub delivery_state: i32,
}

struct MessageViewPromoPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for MessageViewPromoPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn cursor_flash_cycle(&self) -> Duration {
        Duration::ZERO
    }
}

/// Render rig for the message-view promo screenshot.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process — see
/// `compose_send.rs::ComposeSendFrame::new`'s identical note. Callers must
/// ensure exactly one [`MessageViewPromoFrame::new`] runs per process.
pub struct MessageViewPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: MessageViewScreenUi,
}

impl MessageViewPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(MessageViewPromoPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = MessageViewScreenUi::new().expect("MessageViewScreenUi::new");
        ui.show().expect("MessageViewScreenUi::show");

        MessageViewPromoFrame { window, ui }
    }

    /// Set the header's repeater signal-meter reading (ADR-0010): 0 =
    /// direct-only ring, 1..=5 = filled-bar count.
    pub fn set_signal_level(&self, bars: i32) {
        self.ui.set_signal_level(bars);
    }

    /// Set the header's coarse battery-level bucket
    /// (`meshcadet-battery-glanceable-indicator`): 0 = Unknown, 1 =
    /// Charging, 2..=5 = Critical/Low/Medium/High.
    pub fn set_battery_level(&self, level: i32) {
        self.ui.set_battery_level(level);
    }

    /// Seed the thread with `contact_name` + `messages`, and scroll to the
    /// bottom the same way `MessageViewScreen::set_messages` does.
    pub fn set_thread(&self, contact_name: &str, messages: &[PromoMessage]) {
        self.ui.set_contact_name(contact_name.into());
        let model: VecModel<MessageEntry> = VecModel::default();
        for m in messages {
            model.push(MessageEntry {
                text: m.text.into(),
                from_name: m.from_name.into(),
                time_str: m.time_str.into(),
                is_ours: m.is_ours,
                delivery_state: m.delivery_state,
                mention_tier: 0,
            });
        }
        self.ui.set_messages(ModelRc::new(model));
        self.ui.invoke_scroll_to_bottom();
    }

    /// Advance Slint's animation clock and render one frame.
    pub fn render(&self) -> Vec<Rgb565Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();

        let mut framebuffer = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
        let rendered = self.window.draw_if_needed(|renderer| {
            renderer.render(&mut framebuffer, WIDTH as usize);
        });
        assert!(
            rendered,
            "message-view promo frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for MessageViewPromoFrame {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert a rendered RGB565 framebuffer to an `image::RgbImage` (RGB8) for
/// PNG export — same conversion every other `ui_sim` render module
/// duplicates locally.
pub fn framebuffer_to_rgb_image(
    framebuffer: &[Rgb565Pixel],
    width: u32,
    height: u32,
) -> image::RgbImage {
    let mut img = image::RgbImage::new(width, height);
    for (i, px) in framebuffer.iter().enumerate() {
        let r5 = (px.0 >> 11) & 0x1F;
        let g6 = (px.0 >> 5) & 0x3F;
        let b5 = px.0 & 0x1F;
        let r8 = ((r5 << 3) | (r5 >> 2)) as u8;
        let g8 = ((g6 << 2) | (g6 >> 4)) as u8;
        let b8 = ((b5 << 3) | (b5 >> 2)) as u8;
        let x = (i as u32) % width;
        let y = (i as u32) / width;
        img.put_pixel(x, y, image::Rgb([r8, g8, b8]));
    }
    img
}
