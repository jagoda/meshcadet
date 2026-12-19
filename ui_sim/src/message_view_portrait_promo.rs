// SPDX-License-Identifier: GPL-3.0-only
//! Host-native render rig for the PORTRAIT (Heltec 240x320) message view.
//!
//! This is the host half of the ADR-0018 D1/D2 split: the firmware compiles
//! exactly one of `firmware/src/ui/screens/message_view.rs` (T-Deck
//! landscape) and `message_view_portrait.rs` (Heltec portrait), selected by
//! the `board-heltec-v4` feature in `screens/mod.rs`. The landscape rig
//! (`message_view_promo.rs`) is the golden-gated T-Deck oracle and is
//! deliberately untouched; this rig exists so the portrait composition can be
//! rendered and reviewed at its own frame before anyone flashes it, and so
//! `xtask verify-screen-markup-drift` has something to bind
//! `message_view_portrait.rs` to.
//!
//! The `slint!{}` block below is the firmware file's block with exactly two
//! documented differences — the relative import paths (`ui_sim/src` is one
//! directory deeper than `firmware/src/ui/screens`) and the backdrop binding
//! (the real screen takes a Rust-shared `Image`; this single-consumer rig
//! binds the same `starfield_full.png` asset literal). Both are listed as
//! `Substitution`s in `xtask/src/screen_markup_drift.rs`.
//!
//! There is deliberately **no portrait golden baseline** yet: ADR-0018 D8
//! schedules the per-(board, orientation) golden axis as its own change, and
//! this change's hard constraint is that
//! `ui_sim/tests/golden/framebuffers.golden` stays untouched. The companion
//! test (`tests/portrait_message_view.rs`) therefore checks the cheap
//! invariants a layout regression would break — 240x320, and a composition
//! that actually painted rather than collapsing to one colour.
//!
//! Slint enforces a process-wide `Platform` singleton, so this rig must run
//! in its own process (one `cargo run --bin portrait_capture
//! message_view_portrait` invocation, one integration-test binary).

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use slint::{ModelRc, PhysicalSize, VecModel};

/// Portrait message-view rig size — the Heltec boot frame (ADR-0018 D1).
pub const WIDTH: u32 = 240;
pub const HEIGHT: u32 = 320;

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

    export component MessageViewScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.bg-space;

        // ── One-shot screen-entry animation ──
        // `MessageViewScreen::new()` (`ui/mod.rs::navigate_to_message_view`)
        // constructs a FRESH `MessageViewScreenUi` every time the user
        // (re-)enters a thread, so this `init =>` fade-in fires exactly once
        // per visit — same mechanism the landscape composition uses.
        in-out property <float> content_opacity: 0;
        animate content_opacity { duration: 200ms; easing: ease-out; }
        init => { content_opacity = 1; }

        // ── Comet-on-notify trigger ── see `message_view.rs`'s identical
        // property doc for the full firing rule (Rust flips this `false ->
        // true` from `MessageViewScreen::set_messages` when this thread's
        // received-message count genuinely increases).
        in-out property <bool> notify_trigger: false;

        // Drives the Write button's `RocketOnSend` one-shot — flipped `true`
        // inline in the Write button's own `clicked` handler below and
        // auto-reset by the sibling `Timer`.
        in-out property <bool> rocket_trigger: false;

        in property <string>          contact_name;
        in property <[MessageEntry]>  messages;
        // Repeater signal-meter reading (ADR-0010): 0 = direct-only,
        // 1..=5 = bars. Pushed by `MessageViewScreen::set_signal_level`.
        in property <int>             signal_level: 0;
        // Coarse battery-level bucket: 0 = Unknown, 1 = Charging, 2..=4 =
        // Low/Partial/Full. Pushed by `MessageViewScreen::set_battery_level`.
        in property <int>             battery_level: 0;

        callback back_pressed;
        callback compose_pressed;

        // Auto-reset for `rocket_trigger` — identical mechanism and duration
        // to the landscape composition's own Timer.
        Timer {
            interval: 500ms;
            running: root.rocket_trigger;
            triggered => { root.rocket_trigger = false; }
        }

        // Pin the message list to the newest entry — see
        // `message_view.rs`'s identical function doc.
        public function scroll_to_bottom() {
            flick.viewport-y = min(0px, flick.height - flick.viewport-height);
        }

        // Trackball roll — see `message_view.rs`'s identical function doc.
        public function scroll_by(delta_px: int) {
            flick.viewport-y = max(
                min(0px, flick.height - flick.viewport-height),
                min(0px, flick.viewport-y + delta_px * 1px),
            );
        }

        // Full-window dim starfield backdrop, declared first so it paints
        // behind the header, the list and the bottom bar. Sized to the
        // portrait frame — `SpaceBackdrop`'s own default is the landscape
        // 320x240, which would leave the bottom 80px of this frame bare.
        SpaceBackdrop {
            source: @image-url("../../firmware/assets/space/starfield_full.png");
            width: parent.width;
            height: parent.height;
        }

        VerticalLayout {
            // Screen-entry one-shot fade-in — see `content_opacity`'s doc.
            opacity: content_opacity;

            // ── Header bar ──────────────────────────────────────────────────
            // Shared `StatusBar` at the portrait 44px band. The 44px slabs
            // are the back button's whole hit target (see this file's
            // module doc, "What changes"); the chevron's hover highlight
            // still hugs the glyph at 34px.
            StatusBar {
                bar-height: 44px;
                title: contact_name;
                back-width: 44px;
                trailing-width: 44px;
                back-highlight-width: 34px;
                back-highlight-fill: Theme.surface-raised;
                show-comet: true;
                comet-play: root.notify_trigger;
                signal-level: root.signal_level;
                battery-level: root.battery_level;
                back_pressed => { root.back_pressed(); }
            }

            // ── Message list ────────────────────────────────────────────────
            // `MessageBubble` overrides are the portrait numbers this frame
            // owns (gutters and padding per the module doc). Everything the
            // component does not name here — tri-state ack, mention fills,
            // name line, timestamp caption — is shared structure and stays
            // at the component's own defaults.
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
                        gutter-wide:    28px;
                        gutter-narrow:  8px;
                        bubble-radius:  10px;
                        bubble-padding-left:   12px;
                        bubble-padding-right:  12px;
                        bubble-padding-top:    6px;
                        bubble-padding-bottom: 6px;
                        ack-gap:        6px;
                        line-gap:       2px;
                        body-font-size: Theme.size-body;
                        caption-font-size: Theme.size-caption;
                        ack-font-size:  Theme.size-caption;
                    }
                }
            }

            // ── Compose button ──────────────────────────────────────────────
            // 52px bar holding a 150x44 pill: the 44px floor is what sets
            // both numbers (see the module doc). The translucent `surface`
            // wash is the landscape composition's backdrop-through treatment,
            // kept so the full-window starfield shows behind and below the
            // button here too.
            Rectangle {
                height: 52px;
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
                    padding: 4px;

                    Rectangle {
                        width: 150px;
                        height: 44px;
                        background: write_touch.has-hover ? Theme.brand-signal-bright : Theme.brand-signal;
                        animate background { duration: 120ms; easing: ease-out; }
                        border-radius: 22px;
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
                        // does not perturb the pill's fixed 150x44 size or the
                        // bar's layout flow.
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

/// One seeded message bubble, mirroring the firmware's `MessageEntry`
/// tri-state `delivery_state` contract (0 = Pending, 1 = Acked,
/// 2 = Undelivered).
pub struct PromoMessage {
    pub text: &'static str,
    pub from_name: &'static str,
    pub time_str: &'static str,
    pub is_ours: bool,
    pub delivery_state: i32,
}

struct MessageViewPortraitPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
}

impl Platform for MessageViewPortraitPlatform {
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

/// Render rig for the portrait message view.
///
/// # Panics
/// Panics if a Slint platform is already installed in this process. Callers
/// must ensure exactly one [`MessageViewPortraitPromoFrame::new`] runs per
/// process.
pub struct MessageViewPortraitPromoFrame {
    window: Rc<MinimalSoftwareWindow>,
    ui: MessageViewScreenUi,
}

impl MessageViewPortraitPromoFrame {
    pub fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        slint::platform::set_platform(Box::new(MessageViewPortraitPlatform {
            window: window.clone(),
            start: Instant::now(),
        }))
        .expect("Slint platform already set in this process");
        crate::register_device_font(&window);

        let ui = MessageViewScreenUi::new().expect("MessageViewScreenUi::new");
        ui.show().expect("MessageViewScreenUi::show");

        MessageViewPortraitPromoFrame { window, ui }
    }

    /// Set the header's repeater signal-meter reading (ADR-0010).
    pub fn set_signal_level(&self, bars: i32) {
        self.ui.set_signal_level(bars);
    }

    /// Set the header's coarse battery-level bucket.
    pub fn set_battery_level(&self, level: i32) {
        self.ui.set_battery_level(level);
    }

    /// Seed the thread and scroll to the newest message the same way
    /// `MessageViewScreen::set_messages` does.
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

    /// Advance Slint's animation clock and render one frame at 240x320.
    pub fn render(&self) -> Vec<Rgb565Pixel> {
        slint::platform::update_timers_and_animations();
        self.window.request_redraw();

        let mut framebuffer = vec![Rgb565Pixel(0); (WIDTH * HEIGHT) as usize];
        let rendered = self.window.draw_if_needed(|renderer| {
            renderer.render(&mut framebuffer, WIDTH as usize);
        });
        assert!(
            rendered,
            "portrait message-view frame was not dirty — nothing painted"
        );
        framebuffer
    }
}

impl Default for MessageViewPortraitPromoFrame {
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
