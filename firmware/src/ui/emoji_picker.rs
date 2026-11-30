// SPDX-License-Identifier: GPL-3.0-only
//! Rust half of the shared emoji-picker component (`ui/emoji_picker.slint`):
//! turns `protocol::emoji::EMOJI_TABLE` into the six per-category models the
//! picker's tab row swaps between.
//!
//! # Why the cell type is a parameter, not a name
//!
//! `EmojiCell` is a Slint struct, and `slint::slint!` generates one Rust type
//! per macro expansion. The firmware crate compiles exactly one compose
//! screen per board (`screens/mod.rs`'s `#[path]` selection), and each
//! screen's `slint!{}` block imports `emoji_picker.slint` itself — so
//! `screens::compose::EmojiCell` and `screens::compose::…` on the other board
//! are two distinct generated types, neither of which this module can name.
//! The table walk and the category ordering (the part that would be
//! duplicated, and the part that can silently mis-wire a tab) therefore live
//! here once, and each caller passes the one-line constructor for its own
//! generated cell type:
//!
//! ```ignore
//! let models = picker_models(|e| EmojiCell {
//!     codepoint_str: e.codepoint.to_string().into(),
//!     label: e.label.into(),
//!     emoji_image: crate::ui::emoji_color::image_for_codepoint(e.codepoint),
//! });
//! ```
//!
//! This is the same split as the Slint half: structure shared, the caller's
//! numbers/data its own. Both compose screens must feed every entry through
//! [`crate::ui::emoji_color::image_for_codepoint`] — the T-Deck build always
//! did, and `board-heltec-v4` now does too (that call is the only thing that
//! keeps the generated colour atlas out of the linker's dead-data removal;
//! see `emoji_color.rs`'s module doc).

use protocol::emoji::{EmojiEntry, EMOJI_CATEGORIES, EMOJI_TABLE};

/// The six per-category cell models plus the tab labels, in
/// `protocol::emoji::EMOJI_CATEGORIES` order.
///
/// `C` is the caller's generated `EmojiCell` type (see this module's doc).
pub struct PickerModels<C> {
    pub faces: slint::ModelRc<C>,
    pub gestures: slint::ModelRc<C>,
    pub hearts: slint::ModelRc<C>,
    pub nature: slint::ModelRc<C>,
    pub fun: slint::ModelRc<C>,
    pub objects: slint::ModelRc<C>,
    /// The six tab labels, in the same order as the models above.
    pub category_names: slint::ModelRc<slint::SharedString>,
}

/// Build the `EmojiPickerGrid` model for one picker tab: every
/// `protocol::emoji::EMOJI_TABLE` entry whose `category` matches, in table
/// order (so each category's on-screen ordering matches its source-order
/// grouping in `emoji.rs`).
///
/// `to_cell` converts one table row into the caller's generated
/// `EmojiCell`; see this module's doc for why that cannot be named here.
pub fn cells_for_category<C: Clone + 'static>(
    category: &'static str,
    to_cell: impl Fn(&EmojiEntry) -> C,
) -> slint::ModelRc<C> {
    let cells: slint::VecModel<C> = slint::VecModel::default();
    for entry in EMOJI_TABLE.iter().filter(|e| e.category == category) {
        cells.push(to_cell(entry));
    }
    slint::ModelRc::new(cells)
}

/// Build all six per-category models and the tab labels in one call.
///
/// `EMOJI_CATEGORIES` has exactly 6 entries (pinned by
/// `protocol::emoji`'s own `every_category_has_sixteen_entries` test) —
/// indexing panics instead of silently mis-wiring a tab if that ever
/// changes, the same convention the pre-extraction
/// `compose.rs::ComposeScreen::new` used.
pub fn picker_models<C: Clone + 'static>(to_cell: impl Fn(&EmojiEntry) -> C) -> PickerModels<C> {
    let names: slint::VecModel<slint::SharedString> = slint::VecModel::default();
    for &category in EMOJI_CATEGORIES {
        names.push(category.into());
    }
    PickerModels {
        faces: cells_for_category(EMOJI_CATEGORIES[0], &to_cell),
        gestures: cells_for_category(EMOJI_CATEGORIES[1], &to_cell),
        hearts: cells_for_category(EMOJI_CATEGORIES[2], &to_cell),
        nature: cells_for_category(EMOJI_CATEGORIES[3], &to_cell),
        fun: cells_for_category(EMOJI_CATEGORIES[4], &to_cell),
        objects: cells_for_category(EMOJI_CATEGORIES[5], &to_cell),
        category_names: slint::ModelRc::new(names),
    }
}
