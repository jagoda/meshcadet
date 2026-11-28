// SPDX-License-Identifier: GPL-3.0-only
//! First-boot unprovisioned screen — PORTRAIT (Heltec 240x320) arrangement.
//!
//! # Why this file exists (ADR-0018 D1/D2)
//!
//! `unprovisioned.rs` stays the T-Deck's verified landscape composition and is
//! NOT touched by this file; `screens/mod.rs` compiles exactly one of the two
//! behind the `board-heltec-v4` feature (ADR-0016 D6's compile-time selection
//! pattern), so the T-Deck binary never contains this markup and its golden
//! baseline cannot move.
//!
//! The information the screen carries is unchanged, and so is the wording the
//! admin reads: "📻 retired → Cadet hero bitmap" (this file's landscape
//! sibling's module doc, point 2), the "MeshCadet" wordmark with its one-shot
//! glow-in border, "Ask an admin to connect / via USB to set up.", the
//! "Device key:" label and the device's Ed25519 public key. What changes is
//! the arrangement — and, for the public key, its type size (see
//! "Legibility at 240px" below).
//!
//! # Art strategy — no new asset, composed from the existing motifs
//!
//! The landscape screen draws a **320x40 `starfield.png` header strip** plus a
//! **40x40 `planet_corner.png` accent**, at absolute 320px coordinates (two
//! such `Image`s in each of this file's landscape sibling's two `cfg`
//! variants). Neither survives a 240px frame unchanged: the strip is
//! hard-coded `width: 320px` and its star placement spans that width, and the
//! corner accent's `x: 320px - 40px - 8px` is a 320-frame offset.
//!
//! Rather than generate a 240x40 strip, the portrait composition uses the
//! **shared full-window backdrop** (`SpaceBackdrop`, fed the same
//! `ui::backdrop_asset::shared_backdrop_image()` every other screen uses) and
//! the **shared `RingedPlanetCorner` motif** from `ui/motifs.slint` with a
//! frame-relative offset. Three consequences, all wanted:
//!
//! - **Zero new art bytes.** The backdrop is a runtime-shared `Image` (the
//!   same one the seven landed portrait screens already stretch to their
//!   frame — see `gps_status_portrait.rs`'s `SpaceBackdrop { width:
//!   parent.width; height: parent.height; }`); the corner accent is the
//!   already-generated 40x40 PNG. This screen's only added embedded bytes are
//!   this Document's own copies of the two small mascot/corner bitmaps.
//! - **Consistency with the rest of the portrait UI.** All seven landed
//!   portrait screens sit on the full-window dim starfield; a portrait
//!   unprovisioned screen with a 240-wide header strip instead would be the
//!   one screen whose backdrop scale differs from its neighbours.
//! - **No structured art is resized.** The whole-window backdrop is uniform
//!   procedural star noise (nothing to distort); the 40x40 ringed planet is
//!   square and merged at its native size, just at the portrait frame's own
//!   top-right inset. The 64x64 Cadet is likewise drawn at its native size
//!   (via the shared `CadetIdle` component) — never scaled with the frame.
//!
//! # Composition (240x320)
//!
//! A single centred column, with 12px side insets so the wrapping text never
//! touches the panel edge:
//!
//! ```text
//!   0 ┌──────────────────────────────┐
//!     │  starfield (shared)     ╭──╮ │  ringed planet: 40px, 8px inset
//!  42 │        ┌────────┐      ╰──╯ │
//!     │        │ cadet  │           │  64px hero bitmap (one-shot bob-in)
//! 106 │        └────────┘           │
//! 116 │   ╭────────────────────╮    │  40px wordmark box, 28px text,
//!     │   │    MeshCadet       │    │  one-shot glow-in border
//! 156 │   ╰────────────────────╯    │
//! 166 │   Ask an admin to connect   │  14px, 2 lines
//!     │   via USB to set up.        │
//! 224 │        Device key:          │  10px label
//! 244 │  3f9a…  (64 hex chars,      │  10px key, wrapped over two lines
//!     │   wrapped…)                 │
//! 320 └──────────────────────────────┘
//! ```
//!
//! (Rows are the committed render's measured painted spans; the render is the
//! authority if a future change moves them.)
//!
//! # Legibility at 240px (the one type-size change)
//!
//! The public key is the only thing on this screen the admin has to
//! transcribe, and portrait has the vertical room the landscape frame lacks,
//! so it graduates from `Theme.size-badge` (8px, the landscape value) to
//! `Theme.size-meta` (10px). Both are registered `PIXEL_SIZES` members, so
//! this is a per-orientation value from the shared scale (ADR-0018 D2), not a
//! new size. At 10px a 64-character hex string occupies two wrapped lines in
//! the 216px content box; `wrap: word-wrap` breaks long words at any
//! character (Slint's `TextWrap::WordWrap` contract), so no character is
//! dropped — `ui_sim/tests/portrait_unprovisioned.rs` asserts every hex
//! character of the sample key is painted, which is the "do not lose
//! information to fit" check.
//!
//! The instruction keeps its exact landscape wording (information is not
//! rephrased) at `Theme.size-body-lg` (14px): its longest line, "Ask an admin
//! to connect", measures 168px at the on-device bitmap font, comfortably
//! inside the 216px content box.
//!
//! # One `slint!{}` block here, two in `unprovisioned.rs`
//!
//! The landscape module ships a production variant and a
//! `#[cfg(feature = "diagnostics")]` variant as two separate `slint!{}`
//! blocks. This file deliberately ships ONE block with the diagnostics
//! counter gated by `diagnostics_visible` instead: `xtask
//! verify-screen-markup-drift` binds one `slint!{}` block per screen/rig pair
//! (`compare_pair` fails outright on a file with two), and a portrait screen
//! whose review render is committed must be bindable to that render rig.
//! Production behaviour is identical — `diagnostics_visible` defaults to
//! `false`, so the counter is not part of the layout and paints nothing —
//! and the `set_rx_bytes` wrapper method is still `#[cfg(feature =
//! "diagnostics")]`-only, exactly like the landscape module's.

slint::slint! {
    import { Theme } from "../theme.slint";
    import { CadetIdle, RingedPlanetCorner, SpaceBackdrop } from "../motifs.slint";

    export component UnprovisionedScreenUi inherits Window {
        // Root WindowItem size comes from the platform-set logical frame
        // (`MinimalSoftwareWindow::set_size`). Do not pin 240x320 here: a
        // Window root has no `parent`, and orientation changes must reflow.
        background: Theme.space-deep;

        // Shared full-window starfield texture, set once by Rust right after
        // construction (`ui::backdrop_asset::shared_backdrop_image()`) — see
        // this file's "Art strategy" doc.
        in property <image> backdrop_image;

        // ── One-shot animations (same language as the landscape module) ──────
        // Logo-border glow-in: starts hidden, `init` writes the old static
        // settled alpha, which is the value change that fires the transition.
        in-out property <float> glow_opacity: 0.0;
        animate glow_opacity {
            duration: 1200ms;
            easing: ease-in-out;
        }

        // Whole-screen one-shot entry fade.
        in-out property <float> reveal_opacity: 0;
        animate reveal_opacity { duration: 200ms; easing: ease-out; }

        // One-shot "mascot-bob" — the Cadet settles in from a small upward
        // offset instead of popping in flat-footed.
        in-out property <length> mascot_bob_y: -10px;
        animate mascot_bob_y { duration: 450ms; easing: ease-out; }

        init => {
            self.reveal_opacity = 1.0;
            self.glow_opacity = 0.4;
            self.mascot_bob_y = 0px;
        }

        // Properties set from Rust
        in property <string> pubkey_hex;

        // Live stdin RX byte counter — diagnostics builds only. Both the text
        // and its visibility are plain properties so this file needs only one
        // `slint!{}` block; `UnprovisionedScreen::new` turns the row on under
        // `--features diagnostics` and never touches it otherwise. See this
        // file's "One `slint!{}` block" doc.
        in property <string> rx_bytes_str: "";
        in property <bool> diagnostics_visible: false;

        // ── Baked celestial scenery, declared first so it paints BEHIND the
        //    foreground column (Slint z-orders by declaration order). ───────
        // Full-window dim starfield: the landscape module's 320x40 header
        // strip replaced by the shared portrait backdrop (see "Art strategy").
        SpaceBackdrop {
            source: backdrop_image;
            width: parent.width;
            height: parent.height;
        }
        // Ringed planet corner accent — the same shared 40x40 motif, at the
        // portrait frame's own top-right inset.
        RingedPlanetCorner {
            x: parent.width - 40px - 8px;
            y: 8px;
        }

        VerticalLayout {
            width: 100%;
            height: 100%;
            alignment: center;
            padding-left: 12px;
            padding-right: 12px;
            padding-top: 12px;
            spacing: 10px;
            opacity: reveal_opacity;

            // Cadet mascot — hero bitmap, native 64px, centered by
            // arithmetic (robust against the layout's cross-axis
            // distribution). Never scaled with the frame.
            Rectangle {
                width: 100%;
                height: 64px;
                background: transparent;
                CadetIdle {
                    x: (parent.width - self.width) / 2;
                    y: mascot_bob_y;
                }
            }

            // Wordmark, with the one-shot glow border.
            Rectangle {
                width: 100%;
                height: 40px;
                background: transparent;
                border-radius: 12px;
                border-width: 2px;
                border-color: Theme.brand-signal.with-alpha(glow_opacity);

                Text {
                    text: "MeshCadet";
                    font-size: Theme.size-hero; // 28px, same as landscape
                    font-weight: 700;
                    color: Theme.brand-signal;
                    horizontal-alignment: center;
                    vertical-alignment: center;
                }
            }

            // Instruction — exact landscape wording and size.
            Text {
                text: "Ask an admin to connect\nvia USB to set up.";
                font-size: Theme.size-body-lg; // 14px
                color: Theme.text-secondary;
                horizontal-alignment: center;
                wrap: word-wrap;
                width: 100%;
            }

            // Spacer: separates the "what this is" group from the "what the
            // admin needs from it" group.
            Rectangle { height: 6px; background: transparent; }

            // Public key (the admin needs this to add the device as a contact).
            // 10px instead of the landscape 8px — see "Legibility at 240px".
            Text {
                text: "Device key:";
                font-size: Theme.size-meta; // 10px
                color: Theme.text-muted;
                horizontal-alignment: center;
                width: 100%;
            }
            Text {
                text: pubkey_hex;
                font-size: Theme.size-meta; // 10px (landscape: size-badge 8px)
                color: Theme.text-muted;
                horizontal-alignment: center;
                wrap: word-wrap;
                width: 100%;
            }

            // Live RX counter — not in the layout (and unpainted) unless a
            // diagnostics build turns it on.
            Text {
                text: rx_bytes_str;
                visible: diagnostics_visible;
                font-size: Theme.size-caption; // 9px
                color: Theme.ok;
                horizontal-alignment: center;
                width: 100%;
            }
        }
    }
}

/// Rust-side wrapper for the portrait unprovisioned screen component.
///
/// Public API is identical to `unprovisioned.rs`'s wrapper, so `ui/mod.rs`
/// drives one type name on both boards.
pub struct UnprovisionedScreen {
    component: self::UnprovisionedScreenUi,
}

impl UnprovisionedScreen {
    pub fn new() -> anyhow::Result<Self> {
        let component = self::UnprovisionedScreenUi::new()
            .map_err(|e| anyhow::anyhow!("slint component init: {:?}", e))?;
        component.set_backdrop_image(crate::ui::backdrop_asset::shared_backdrop_image());
        #[cfg(feature = "diagnostics")]
        {
            // Turns on the RX counter row (invisible in production builds —
            // see this file's "One `slint!{}` block" doc).
            component.set_diagnostics_visible(true);
            component.set_rx_bytes_str("RX: — bytes".into());
        }
        component.show()
            .map_err(|e| anyhow::anyhow!("slint window show: {:?}", e))?;
        Ok(UnprovisionedScreen { component })
    }

    /// Update the displayed public key (called once after identity is known).
    pub fn set_pubkey_hex(&self, hex: &str) {
        self.component.set_pubkey_hex(hex.into());
    }

    /// Update the live stdin RX byte counter on the screen.
    ///
    /// Available only with `--features diagnostics`; compiled out of production.
    #[cfg(feature = "diagnostics")]
    pub fn set_rx_bytes(&self, n: u32) {
        self.component
            .set_rx_bytes_str(format!("RX: {} bytes", n).into());
    }

    /// Re-attach this (already-constructed) component as the window's
    /// current one — see `message_view.rs`'s identical `show()` doc for the
    /// screen-lock D3 retained-overlay rationale.
    pub fn show(&self) {
        self.component.show().ok();
    }

    pub fn hide(&self) {
        self.component.hide().ok();
    }
}
