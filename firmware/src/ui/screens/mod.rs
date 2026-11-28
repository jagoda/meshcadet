// SPDX-License-Identifier: GPL-3.0-only
//! Screen module hub.
//!
//! Each screen module below (`unprovisioned`, `contact_list`, etc.) exposes a
//! Slint component defined with the `slint!{}` macro plus a thin Rust wrapper
//! struct. The component is created once and held by the wrapper; only the
//! **active** wrapper's component is rendered.
//!
//! # Navigation
//!
//! Navigation state itself does NOT live here. `ui::mod::ActiveScreen` (an
//! enum owning the live component instance per variant, replaced wholesale on
//! navigation) is the single source of truth for "what screen is showing" —
//! see its doc comment for why: an earlier design kept a lightweight
//! stack-of-tags (`ScreenState`/`Screen`/`PinReason`) here that never held an
//! actual Slint component, which left the software renderer with nothing to
//! draw on navigation (the gear→PIN-pad blank-display bug). That stack
//! abstraction was replaced outright by `ActiveScreen` and is not reinstated
//! here.

// The unprovisioned screen has one compiled arrangement per board, same
// pattern as the contact list below: the portrait composition draws the
// shared full-window backdrop + motifs instead of the landscape 320px header
// strip/corner offsets, and only the selected module is handed to `slint!{}`
// (ADR-0018 D1/D2). Both export `UnprovisionedScreen` /
// `UnprovisionedScreenUi`.
#[cfg(not(feature = "board-heltec-v4"))]
pub mod unprovisioned;
#[cfg(feature = "board-heltec-v4")]
#[path = "unprovisioned_portrait.rs"]
pub mod unprovisioned;
// The contact list has one compiled arrangement per board. Both modules export
// the SAME wrapper/component name (`ContactListScreen` /
// `ContactListScreenUi`), so the rest of the UI code is board-agnostic; the
// unselected orientation's markup is never handed to `slint!{}` and therefore
// never contributes bytes to the image (ADR-0018 D1/D2).
#[cfg(not(feature = "board-heltec-v4"))]
pub mod contact_list;
#[cfg(feature = "board-heltec-v4")]
#[path = "contact_list_portrait.rs"]
pub mod contact_list;
#[cfg(not(feature = "board-heltec-v4"))]
pub mod message_view;
// Same board-feature split as the contact list: the message view is a
// landscape stack on the T-Deck and a portrait one on the Heltec, and only
// the selected module's markup is ever handed to `slint!{}` (ADR-0018
// D1/D2). Both export `MessageViewScreen`/`MessageViewScreenUi`.
#[cfg(feature = "board-heltec-v4")]
#[path = "message_view_portrait.rs"]
pub mod message_view;
// Compose splits the same way, for the same reason plus ADR-0016 D6's
// text-entry axis: the T-Deck's physical QWERTY is its only text path, while
// the Heltec has no keyboard and needs the on-screen one. Both modules export
// `ComposeScreen`/`ComposeScreenUi`, so `ui/mod.rs` drives one type name; the
// Heltec module is the only thing that imports `ui/osk.slint`, so a default
// (T-Deck) build never expands it and the keyboard contributes no bytes to
// that image.
#[cfg(not(feature = "board-heltec-v4"))]
pub mod compose;
#[cfg(feature = "board-heltec-v4")]
#[path = "compose_heltec.rs"]
pub mod compose;

// ADR-0016 D6: the compiled text-entry implementation and the board model's
// declared capability are the same fact, not two claims kept in sync by
// review. Each compose module exports the method it implements; the selected
// board exports the method its table declares. A build that compiles one and
// declares the other is a compile error here.
//
// The comparison is `const`, so it costs no code and cannot be skipped at
// runtime. It is the audit the ADR asks for: `BoardProfile::text_entry` is
// only useful if the module actually compiled is the one it names.
const _: () = {
    use firmware_core::board::TextEntry;
    match crate::board_pins::BOARD.text_entry() {
        Some(declared) => assert!(
            matches!(
                (declared, compose::TEXT_ENTRY),
                (TextEntry::PhysicalKeyboard, TextEntry::PhysicalKeyboard)
                    | (TextEntry::OnScreen, TextEntry::OnScreen)
            ),
            "the compiled compose module disagrees with the board's declared text entry (ADR-0016 D6)"
        ),
        None => assert!(
            false,
            "a compose module is compiled but this board has no text-entry capability"
        ),
    }
};

#[cfg(not(feature = "board-heltec-v4"))]
pub mod pin_entry;
// Same board-feature split as the contact list and the message view: the PIN
// pad's key box is a portrait/square-ish number on the Heltec and a wide
// 36px-tall strip on the T-Deck, and only the selected module's markup is
// ever handed to `slint!{}` (ADR-0018 D1/D2). Both export
// `PinEntryScreen`/`PinEntryScreenUi`.
#[cfg(feature = "board-heltec-v4")]
#[path = "pin_entry_portrait.rs"]
pub mod pin_entry;
#[cfg(not(feature = "board-heltec-v4"))]
pub mod admin_menu;
// ADR-0018 D7: the admin menu stays portrait on the Heltec and stacks its
// label/value rows rather than rotating for width. Only the selected module's
// markup is handed to `slint!{}` (ADR-0018 D1/D2). Both export
// `AdminMenuScreen`/`AdminMenuScreenUi`.
#[cfg(feature = "board-heltec-v4")]
#[path = "admin_menu_portrait.rs"]
pub mod admin_menu;
#[cfg(not(feature = "board-heltec-v4"))]
pub mod gps_status;
// Read-only rows stack vertically on both frames, but the row numbers are
// transposed (240px of value column vs 320px), so the same shared
// `status_row.slint` is composed per frame. Only the selected module's markup
// is handed to `slint!{}` (ADR-0018 D1/D2). Both export
// `GpsStatusScreen`/`GpsStatusScreenUi`.
#[cfg(feature = "board-heltec-v4")]
#[path = "gps_status_portrait.rs"]
pub mod gps_status;
// Splash is the other board-split screen: the landscape composition is built
// around a 320x240 backdrop, a 320x72 `PlanetHorizon` at a fixed `y: 198px`,
// and a 320-wide logo/choreography; the portrait one has its own 240x72
// horizon asset and a re-timed ripple (see the two modules' docs). Only the
// selected module's markup is handed to `slint!{}` (ADR-0018 D1/D2), so the
// T-Deck binary never contains the portrait arrangement. Both export
// `SplashScreen` / `SplashScreenUi`.
#[cfg(not(feature = "board-heltec-v4"))]
pub mod splash;
#[cfg(feature = "board-heltec-v4")]
#[path = "splash_portrait.rs"]
pub mod splash;
#[cfg(not(feature = "board-heltec-v4"))]
pub mod lock;
// Same board-feature split as the PIN pad: the lock overlay composes the same
// shared `Keypad`/`PinDots` with the portrait frame's key box on the Heltec
// and the landscape strip on the T-Deck, and only the selected module's markup
// is ever handed to `slint!{}` (ADR-0018 D1/D2). Both export
// `LockScreen`/`LockScreenUi`.
#[cfg(feature = "board-heltec-v4")]
#[path = "lock_portrait.rs"]
pub mod lock;

pub use unprovisioned::UnprovisionedScreen;
pub use contact_list::ContactListScreen;
pub use message_view::MessageViewScreen;
pub use compose::ComposeScreen;
pub use pin_entry::PinEntryScreen;
pub use admin_menu::AdminMenuScreen;
pub use gps_status::GpsStatusScreen;
pub use splash::SplashScreen;
pub use lock::LockScreen;
