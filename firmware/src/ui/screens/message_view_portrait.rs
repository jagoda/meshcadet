// SPDX-License-Identifier: GPL-3.0-only
//! Message view screen — PORTRAIT (Heltec 240x320) arrangement.
//!
//! # Why this file exists (ADR-0018 D1/D2)
//!
//! The T-Deck Plus is landscape 320x240 and the Heltec V4 + TFT kit is
//! portrait 240x320. The frames are TRANSPOSES rather than scales, so the
//! arrangement — which rows a header has, how wide the bubble gutters are,
//! what the bottom bar contains — is written per frame while the STRUCTURE
//! stays in the shared component layer (`message_bubble.slint`,
//! `status_bar.slint`, `motifs.slint`). `screens/mod.rs` compiles exactly ONE
//! of `message_view.rs` (T-Deck landscape) and this file (Heltec portrait)
//! behind the `board-heltec-v4` feature, so the T-Deck binary never contains
//! this markup (ADR-0016 D6's compile-time-selection pattern).
//!
//! The landscape arrangement is untouched: the `ui_sim` golden-framebuffer
//! gate still hashes `message_view_promo` at its committed values, and
//! `xtask verify-screen-markup-drift` still binds that rig to
//! `message_view.rs`. This file has its own rig
//! (`ui_sim/src/message_view_portrait_promo.rs`) and its own drift binding,
//! because a portrait composition with no portrait rig would be as unguarded
//! as the four screens ADR-0016 §D4 already lists.
//!
//! # What changes from the landscape composition
//!
//! The spike measured this as the cheapest reflow (41 changed markup lines):
//! the screen is already a vertical stack, so only the transposed numbers
//! move (see `docs/renders/portrait-spike/README.md`).
//!
//! 1. **Header band 36px -> 44px, and the 64px slabs -> 44px.** The
//!    landscape header widens its leading/trailing slabs to 64px so the
//!    centred title balances; at 240px two 64px slabs would leave only 112px
//!    of title space. 44+44 leaves 132px — enough for a callsign at
//!    `Theme.size-body-lg` — and matches the 44px touch floor the whole
//!    portrait UI uses (the entire slab is the back button's hit target).
//! 2. **Bubble gutters 48px -> 28px, inner padding 20px -> 12px.** The
//!    48px outside gutter is the bubble's max-width constraint (see
//!    `message_bubble.slint`'s module doc); on a 240px frame it would leave
//!    192px of bubble, and the 20px inner padding would leave 152px of text.
//!    28/12 leaves ~180px of text at `Theme.size-body` — the spike's
//!    measured choice.
//! 3. **Bottom bar 40px -> 52px, Write pill 120x28 -> 150x44.** The
//!    landscape pill is 28px tall, below the 44px touch floor this UI claims
//!    everywhere else (and it cannot grow inside a 40px bar). 52px of bar
//!    with 4px padding holds a 44px pill, which is the floor exactly.
//! 4. **The full-window backdrop is sized to the frame** (240x320) instead
//!    of inheriting `SpaceBackdrop`'s 320x240 landscape default.
//!
//! Everything else is behaviour, and it is identical: the one-shot
//! `content_opacity` entry fade, `notify_trigger`'s comet-on-notify firing
//! rule, `rocket_trigger`'s auto-reset Timer, `scroll_to_bottom`/
//! `scroll_by`, the tri-state delivery colour, mention tiers, the ack
//! glyph, timestamps, and the Rust wrapper below (copied byte-for-byte from
//! the landscape module's own wrapper — the two frames differ in composition,
//! not in the model or the handlers).
//!
//! # Touch targets
//!
//! | Target | Size | Verdict |
//! |---|---|---|
//! | Back slab (whole band) | 44x44 | at the floor |
//! | Write pill | 150x44 | at the floor |
//! | Bubble (not interactive) | — | — |
//!
//! Nothing on this screen is below the 44px floor. The cost is geometric,
//! not touch-related: narrower bubbles wrap long messages into more lines, so
//! fewer fit — offset by 320px of height, where the spike measured 4 of 5
//! sample messages visible vs 3 of 5 in landscape.

slint::slint! {
    import { Theme } from "../theme.slint";
    import { StatusBar } from "../status_bar.slint";
    import { MessageBubble } from "../message_bubble.slint";
    import { RocketOnSend, SpaceBackdrop } from "../motifs.slint";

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
        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`).
        in property <image>           backdrop_image;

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
            source: backdrop_image;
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

// `received_total_increased` is pure Rust with no Slint dependency — it now
// lives in `firmware_core::ui::message_view` so its tests execute under
// `cargo test --workspace` (this crate is a detached, cross-compiled
// workspace — see `Cargo.toml`'s doc comment — so a `#[cfg(test)]` block
// written here would type-check but never run). `MessageItem` (plain data,
// no Slint dependency) moved alongside it, together with
// `build_message_items`/`render_mentions`/`wrap_outgoing_mentions` (the
// `UiRuntime` model-builder and its @mention glue that construct/consume
// it — see `firmware/src/ui/mod.rs`'s `refresh_message_view_for`/
// `navigate_to_message_view`/`on_send_message` call sites). `render_mentions`
// and `incoming_message_is_unread` are consumed only inside
// `firmware_core::ui::message_view` (the former) or imported directly from
// there by `ui/mod.rs` (the latter) — re-exported here as `build_message_items`/
// `wrap_outgoing_mentions`/`MessageItem` only, since `firmware`'s single
// `[[bin]]` target has no external re-export surface to keep an unused `pub
// use` alive (`cargo check` warns on it as dead code, unlike a library
// crate). Only this Slint-backed view wrapper stays. See
// `docs/adr/0005-firmware-core-extraction.md`.
use firmware_core::ui::message_view::received_total_increased;
pub use firmware_core::ui::message_view::{build_message_items, wrap_outgoing_mentions, MessageItem};

/// Rust-side wrapper.
pub struct MessageViewScreen {
    component: self::MessageViewScreenUi,
    // Baseline for the comet-on-notify trigger (see `notify_trigger`'s doc in
    // the markup above and `received_total_increased` above) — `None` until
    // the first `set_messages` call on THIS instance records one. `Cell`, not
    // a plain field, because every method here takes `&self` (mirrors
    // `ContactListScreen`'s identical need for its own notify baselines).
    prev_received_count: std::cell::Cell<Option<i32>>,
    // PERSISTENT message model, reconciled in place by `set_messages` rather
    // than replaced wholesale.
    //
    // # Why persistent (repaint-scope optimization)
    //
    // The Slint `SoftwareRenderer` runs in `RepaintBufferType::ReusedBuffer`
    // (dirty-region) mode: `ui/platform.rs::render_if_needed` flushes only the
    // renderer's per-frame dirty region over the shared SPI2 bus. REPLACING a
    // model (`set_messages(ModelRc::new(fresh_vec))`, the previous behavior)
    // makes the renderer conservatively invalidate the WHOLE 320x240 window —
    // every scanline re-flushed — because it cannot diff the old (dropped)
    // repeater instances against the new ones. Updating the SAME model
    // in place (push a newly-arrived row, `set_row_data` a row whose ack state
    // flipped, leave unchanged rows untouched) invalidates ONLY the rows that
    // actually changed, so the static space backdrop + header strip are not
    // re-flushed on every incoming message. Measured on host
    // (`ui_perf/tests/model_update_repaint.rs`): a single new message goes from
    // a 240-line full-window flush to a ~22-line scoped flush — pixel-identical
    // output, far fewer SPI holds competing with the radio during message
    // traffic. `Rc<VecModel>` so this wrapper keeps a live handle while the
    // component owns the same model via `ModelRc`.
    messages_model: std::rc::Rc<slint::VecModel<MessageEntry>>,
}

impl MessageViewScreen {
    pub fn new() -> anyhow::Result<Self> {
        let component = self::MessageViewScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());
        component.show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        // Install ONE persistent, initially empty model on the component; every
        // `set_messages` call reconciles this same instance in place (see the
        // field doc for the repaint-scope rationale).
        let messages_model = std::rc::Rc::new(slint::VecModel::<MessageEntry>::default());
        component.set_messages(slint::ModelRc::from(messages_model.clone()));
        Ok(MessageViewScreen {
            component,
            prev_received_count: std::cell::Cell::new(None),
            messages_model,
        })
    }

    pub fn set_contact_name(&self, name: &str) {
        self.component.set_contact_name(name.into());
    }

    /// Push a fresh repeater signal-meter reading (ADR-0010) into the
    /// header's `SignalMeter` — see `GpsStatusScreen::set_signal_level`'s
    /// identical doc for the `bars` contract.
    pub fn set_signal_level(&self, bars: i32) {
        self.component.set_signal_level(bars);
    }

    /// Push a fresh coarse battery-level bucket into the header's
    /// `BatteryIndicator` — see `GpsStatusScreen::set_battery_level`'s
    /// identical doc for the `level` contract.
    pub fn set_battery_level(&self, level: i32) {
        self.component.set_battery_level(level);
    }

    pub fn set_messages(&self, messages: &[MessageItem]) {
        use slint::Model as _;
        // Reconcile the PERSISTENT model in place instead of replacing it, so a
        // new-message refresh dirties only the changed rows and leaves the
        // static backdrop/header un-reflushed (see `messages_model`'s field doc
        // for the full repaint-scope rationale). The final model content is
        // byte-identical to what the old wholesale-rebuild produced — this is a
        // pure flush-scope change, not a content/order/behavior change.
        let model = &*self.messages_model;
        let mut received_count: i32 = 0;
        let old_len = model.row_count();
        for (i, m) in messages.iter().enumerate() {
            if !m.is_ours {
                received_count += 1;
            }
            let entry = MessageEntry {
                text:           m.text.clone().into(),
                from_name:      m.from_name.clone().into(),
                time_str:       m.time_str.clone().into(),
                is_ours:        m.is_ours,
                delivery_state: m.delivery_state,
                mention_tier:   m.mention_tier,
            };
            if i < old_len {
                // Only write (and thus dirty) a row whose content actually
                // changed — an unchanged row is skipped so it isn't re-flushed.
                // The common live-refresh case (one appended message, earlier
                // rows unchanged) writes nothing here and pushes once below.
                if model.row_data(i).as_ref() != Some(&entry) {
                    model.set_row_data(i, entry);
                }
            } else {
                model.push(entry);
            }
        }
        // Drop any surplus tail rows if the new list is shorter than the old
        // (not expected on the append-only live path, but keeps the model an
        // exact mirror of `messages` for correctness).
        while model.row_count() > messages.len() {
            model.remove(model.row_count() - 1);
        }
        // Layout (and thus `flick.viewport-height`) settles synchronously off
        // the model update above, so it's safe to clamp the scroll position
        // to the bottom in the same call — covers both new-message arrival
        // and initial view entry (both funnel through `set_messages`).
        self.component.invoke_scroll_to_bottom();
        // Comet-on-notify — see `received_total_increased`'s doc. Fires iff
        // this call's received count is a genuine increase over this
        // instance's previously-observed baseline; the baseline is then
        // updated unconditionally (same "compare-then-unconditionally-update"
        // shape as `contact_list.rs`'s `maybe_fire_notify`).
        if received_total_increased(self.prev_received_count.get(), received_count) {
            self.component.set_notify_trigger(true);
        }
        self.prev_received_count.set(Some(received_count));
    }

    pub fn on_back_pressed(&self, cb: impl Fn() + 'static) {
        self.component.on_back_pressed(cb);
    }

    pub fn on_compose_pressed(&self, cb: impl Fn() + 'static) {
        self.component.on_compose_pressed(cb);
    }

    /// Fire `back_pressed` exactly as the header's back button would — used
    /// by the trackball's roll-Left handler so both input paths funnel
    /// through the same navigation logic.
    ///
    /// Driver gating: trackball-only; the Heltec has no trackball (that build has no
    /// `ui::trackball` module), so the API is kept identical on both boards
    /// with an explicit `allow` rather than a `cfg`.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_back_pressed(&self) {
        self.component.invoke_back_pressed();
    }

    /// Fire `compose_pressed` exactly as the "✏ Write" button would — used by
    /// the trackball's Click handler.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn invoke_compose_pressed(&self) {
        self.component.invoke_compose_pressed();
    }

    /// Scroll the thread by `delta_px` (positive = up/older, negative =
    /// down/newer) — see the Slint `scroll_by` function's doc for the clamp.
    /// Used by the trackball's roll-Up/Down handler.
    #[cfg_attr(feature = "board-heltec-v4", allow(dead_code))]
    pub fn scroll_by(&self, delta_px: i32) {
        self.component.invoke_scroll_by(delta_px);
    }

    /// Re-attach this (already-constructed) component as the window's
    /// current one, without rebuilding it — used to re-show the RETAINED
    /// active screen after an unlock (screen-lock plan D3). See
    /// `ui::mod::UiRuntime::show_active_screen`'s doc.
    pub fn show(&self) { self.component.show().ok(); }
    pub fn hide(&self) { self.component.hide().ok(); }
}

// `received_total_increased`'s tests moved to
// `firmware-core/src/ui/message_view.rs` alongside the function — see this
// file's module-level move note above.
