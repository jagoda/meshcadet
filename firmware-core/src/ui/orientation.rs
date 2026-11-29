// SPDX-License-Identifier: GPL-3.0-only
//! Host-testable UI orientation policy (ADR-0018 D1).
//!
//! The panel has one native geometry (240x320) and one rotation per logical
//! frame. Which frame a screen is composed for is a **board fact**, not a
//! property of the screen alone:
//!
//! - The T-Deck Plus is permanently landscape (320x240). It has one physical
//!   frame and must never rotate at runtime — its verified composition is the
//!   only one it has.
//! - The Heltec V4 TFT kit boots portrait (240x320). Every screen is portrait
//!   except [`OrientationScreen::Compose`], which stays landscape because the
//!   on-screen keyboard needs the 320 px width (ADR-0018 D6).
//!
//! This module is pure data plus `const fn`s so the policy is a host test
//! (`cargo test -p firmware-core`) instead of a claim about a cross-compiled
//! binary. `firmware/src/ui/mod.rs` consumes it through
//! [`BoardOrientationPolicy`]; no screen or driver re-derives the table.
//!
//! # Why `rotation_for` returns `Option`
//!
//! `None` is not "unknown" — it means **this board never sends a runtime
//! MADCTL switch**. On the T-Deck every screen resolves to the boot frame, so
//! the display driver is never asked to rotate. `UiRuntime::apply_orientation`
//! treats `None` as a no-op: it logs an error and returns without changing the
//! frame. That refusal is the enforcement of "the T-Deck never rotates"; the
//! `debug_assert!` beside it is documentation only, because no firmware
//! profile evaluates debug assertions.

use crate::board::{BoardId, PanelRotation};

/// A logical UI frame orientation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Orientation {
    /// Native panel orientation: 240x320 on both shipped panels.
    Portrait,
    /// Axes swapped: 320x240 on both shipped panels.
    Landscape,
}

impl Orientation {
    /// The logical `(width, height)` this orientation produces from a panel's
    /// native `(width, height)`.
    pub const fn logical_size(self, native: (u16, u16)) -> (u16, u16) {
        match self {
            Self::Portrait => native,
            Self::Landscape => (native.1, native.0),
        }
    }

    /// The orientation a [`PanelRotation`] produces.
    pub const fn from_panel_rotation(rotation: PanelRotation) -> Self {
        if rotation.swaps_axes() {
            Self::Landscape
        } else {
            Self::Portrait
        }
    }

    /// Stable spelling for logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Portrait => "portrait",
            Self::Landscape => "landscape",
        }
    }
}

/// Every screen the orientation policy distinguishes, plus the lock overlay.
///
/// This is deliberately a small, plain enum rather than a reference to
/// `firmware`'s `ActiveScreen`: it keeps the policy host-testable and gives the
/// table one exhaustive key. A new screen must be added here to compile, which
/// is the point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrientationScreen {
    Splash,
    Unprovisioned,
    ContactList,
    PinEntry,
    AdminMenu,
    MessageView,
    Compose,
    GpsStatus,
    Lock,
}

impl OrientationScreen {
    /// Every screen, so tests can sweep the whole table.
    pub const ALL: &'static [Self] = &[
        Self::Splash,
        Self::Unprovisioned,
        Self::ContactList,
        Self::PinEntry,
        Self::AdminMenu,
        Self::MessageView,
        Self::Compose,
        Self::GpsStatus,
        Self::Lock,
    ];

    /// Stable spelling for logs and test failures.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Splash => "Splash",
            Self::Unprovisioned => "Unprovisioned",
            Self::ContactList => "ContactList",
            Self::PinEntry => "PinEntry",
            Self::AdminMenu => "AdminMenu",
            Self::MessageView => "MessageView",
            Self::Compose => "Compose",
            Self::GpsStatus => "GpsStatus",
            Self::Lock => "Lock",
        }
    }
}

/// The two frame targets of one lock presentation, as returned by
/// [`BoardOrientationPolicy::lock_frame_transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockFrameTransition {
    /// Frame to apply on lock entry — the frame the lock overlay is composed
    /// for.
    pub lock: Orientation,
    /// Frame to apply on unlock — the frame the retained `active_screen` is
    /// composed for.
    pub restore: Orientation,
}

impl LockFrameTransition {
    /// `true` when presenting the lock requires a runtime frame change on this
    /// board's panel.
    ///
    /// `false` means lock entry and unlock both leave the panel alone: either
    /// the lock and the underlying screen share a frame (every portrait Heltec
    /// screen), or the board has one fixed frame at all (the T-Deck, where
    /// [`BoardOrientationPolicy::rotation_for`] is `None` too).
    pub const fn requires_rotation(self) -> bool {
        // Spelled as a pair match (not `lock != restore`): `Orientation` has no
        // const `PartialEq`, and this form is what clippy's
        // `match_like_matches_macro` asks for.
        !matches!(
            (self.lock, self.restore),
            (Orientation::Portrait, Orientation::Portrait)
                | (Orientation::Landscape, Orientation::Landscape)
        )
    }
}

/// The orientation policy for one board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardOrientationPolicy {
    board: BoardId,
}

impl BoardOrientationPolicy {
    /// Select the policy for `board`.
    pub const fn for_board(board: BoardId) -> Self {
        Self { board }
    }

    /// The board this policy belongs to.
    pub const fn board(self) -> BoardId {
        self.board
    }

    /// `true` when this board is allowed to switch its logical frame at
    /// runtime. The T-Deck is not: it has one fixed landscape frame.
    pub const fn supports_runtime_rotation(self) -> bool {
        matches!(self.board, BoardId::HeltecV4)
    }

    /// The orientation `screen` is composed for on this board.
    pub const fn orientation_for(self, screen: OrientationScreen) -> Orientation {
        match self.board {
            // One verified frame. The screen argument is deliberately ignored:
            // there is no per-screen landscape exception on the T-Deck.
            BoardId::TDeckPlus => Orientation::Landscape,
            BoardId::HeltecV4 => match screen {
                // The only landscape screen: the on-screen keyboard needs the
                // 320 px width (ADR-0018 D6). Everything else is portrait.
                OrientationScreen::Compose => Orientation::Landscape,
                _ => Orientation::Portrait,
            },
        }
    }

    /// The orientation a fresh boot lands on, i.e. the real home screen's
    /// frame. The splash precedes it but shares this frame.
    pub const fn boot_orientation(self) -> Orientation {
        self.orientation_for(OrientationScreen::ContactList)
    }

    /// The frame the screen-lock overlay is composed for — always
    /// [`OrientationScreen::Lock`]'s own frame.
    ///
    /// The lock is not a navigation target: it is presented over whatever
    /// screen happened to be up when it tripped, and `firmware/src/ui/mod.rs`
    /// presents it WITHOUT rebuilding that retained screen (screen-lock plan
    /// D3). It therefore cannot inherit the underlying screen's frame — the
    /// one screen whose frame differs here is Compose (landscape, ADR-0018
    /// D6), and a lock tripping with Compose up must still show the portrait
    /// keypad it was composed for rather than a clipped one.
    pub const fn lock_orientation(self) -> Orientation {
        self.orientation_for(OrientationScreen::Lock)
    }

    /// The pair of frames one lock presentation owns: [`LockFrameTransition::lock`]
    /// on lock entry and [`LockFrameTransition::restore`] when unlocking back
    /// to `screen`.
    ///
    /// One function returns both halves so a caller cannot rotate on entry and
    /// forget to rotate back (or the reverse): `UiRuntime::trip_lock` applies
    /// `lock`, `UiRuntime::unlock` applies `restore`, and the two host tests at
    /// the bottom of this module pin the results for both boards — including
    /// that neither frame moves at all on the fixed-frame T-Deck.
    pub const fn lock_frame_transition(self, screen: OrientationScreen) -> LockFrameTransition {
        LockFrameTransition {
            lock: self.orientation_for(OrientationScreen::Lock),
            restore: self.orientation_for(screen),
        }
    }

    /// The MADCTL rotation to apply for `orientation`, or `None` when this
    /// board must not rotate at runtime.
    ///
    /// The T-Deck returns `None` for **both** orientations, not just the one
    /// it boots in — an accidental request for the other frame is a policy
    /// violation, not a rotation. `firmware/src/ui/mod.rs` logs the violation,
    /// refuses the change and leaves the frame where it was; its
    /// `debug_assert!` names the same contract but is documentation, not a
    /// runtime guard (no firmware profile enables debug assertions).
    pub const fn rotation_for(self, orientation: Orientation) -> Option<PanelRotation> {
        match self.board {
            BoardId::TDeckPlus => None,
            BoardId::HeltecV4 => Some(match orientation {
                Orientation::Portrait => PanelRotation::Deg0,
                Orientation::Landscape => PanelRotation::Deg90,
            }),
        }
    }

    /// Convenience: the rotation for `screen`, or `None` on a fixed-frame
    /// board.
    pub const fn rotation_for_screen(self, screen: OrientationScreen) -> Option<PanelRotation> {
        self.rotation_for(self.orientation_for(screen))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NATIVE: (u16, u16) = (240, 320);

    #[test]
    fn orientation_logical_sizes_are_transposes() {
        assert_eq!(Orientation::Portrait.logical_size(NATIVE), (240, 320));
        assert_eq!(Orientation::Landscape.logical_size(NATIVE), (320, 240));
    }

    #[test]
    fn panel_rotation_maps_to_the_expected_frame() {
        assert_eq!(
            Orientation::from_panel_rotation(PanelRotation::Deg0),
            Orientation::Portrait
        );
        assert_eq!(
            Orientation::from_panel_rotation(PanelRotation::Deg90),
            Orientation::Landscape
        );
        assert_eq!(
            Orientation::from_panel_rotation(PanelRotation::Deg180),
            Orientation::Portrait
        );
        assert_eq!(
            Orientation::from_panel_rotation(PanelRotation::Deg270),
            Orientation::Landscape
        );
    }

    #[test]
    fn tdeck_is_landscape_on_every_screen_and_never_rotates() {
        let policy = BoardOrientationPolicy::for_board(BoardId::TDeckPlus);
        assert_eq!(policy.boot_orientation(), Orientation::Landscape);
        assert!(!policy.supports_runtime_rotation());
        for &screen in OrientationScreen::ALL {
            assert_eq!(
                policy.orientation_for(screen),
                Orientation::Landscape,
                "T-Deck screen {} must stay landscape",
                screen.name()
            );
            assert_eq!(
                policy.rotation_for_screen(screen),
                None,
                "T-Deck screen {} must never resolve to a runtime rotation",
                screen.name()
            );
        }
        assert_eq!(policy.rotation_for(Orientation::Portrait), None);
        assert_eq!(policy.rotation_for(Orientation::Landscape), None);
    }

    #[test]
    fn heltec_is_portrait_except_compose() {
        let policy = BoardOrientationPolicy::for_board(BoardId::HeltecV4);
        assert_eq!(policy.boot_orientation(), Orientation::Portrait);
        assert!(policy.supports_runtime_rotation());
        for &screen in OrientationScreen::ALL {
            let expected = if screen == OrientationScreen::Compose {
                Orientation::Landscape
            } else {
                Orientation::Portrait
            };
            assert_eq!(
                policy.orientation_for(screen),
                expected,
                "Heltec screen {} has the wrong frame",
                screen.name()
            );
            assert_eq!(
                policy.rotation_for_screen(screen),
                Some(if expected == Orientation::Portrait {
                    PanelRotation::Deg0
                } else {
                    PanelRotation::Deg90
                }),
                "Heltec screen {} maps to the wrong MADCTL rotation",
                screen.name()
            );
        }
    }

    #[test]
    fn every_screen_is_covered_exactly_once() {
        // The sweep tests above iterate ALL; this pins that ALL actually names
        // every variant (a forgotten variant would otherwise silently escape
        // the policy).
        assert_eq!(OrientationScreen::ALL.len(), 9);
        let mut names: Vec<&'static str> =
            OrientationScreen::ALL.iter().map(|s| s.name()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), OrientationScreen::ALL.len());
    }

    // ── Lock frame: the lock is always presented in its own composed frame ────────
    //
    // `UiRuntime::trip_lock` applies `lock` and `UiRuntime::unlock` applies
    // `restore` through the one runtime-rotation entry point
    // (`apply_orientation`), so these two tests pin the exact frame values
    // those call sites apply. The failure they exist to prevent is the one a
    // pure screen table cannot: a lock that trips while Compose is up must
    // still be presented portrait, or the keypad a user has to type the
    // unlock code into is laid out against the wrong frame.

    #[test]
    fn heltec_lock_entry_forces_the_locks_own_portrait_frame() {
        let policy = BoardOrientationPolicy::for_board(BoardId::HeltecV4);
        assert_eq!(policy.lock_orientation(), Orientation::Portrait);

        for &screen in OrientationScreen::ALL {
            let transition = policy.lock_frame_transition(screen);
            assert_eq!(
                transition.lock,
                Orientation::Portrait,
                "a lock tripped from {} must be presented in the portrait frame it was \
                 composed for",
                screen.name()
            );
            assert_eq!(
                policy.rotation_for(transition.lock),
                Some(PanelRotation::Deg0),
                "the lock frame must resolve to a real MADCTL switch on the Heltec \
                 (screen {})",
                screen.name()
            );
            assert_eq!(
                transition.restore,
                policy.orientation_for(screen),
                "unlocking back to {} must restore that screen's own frame",
                screen.name()
            );
        }

        // Compose is the one screen whose own frame is landscape — the exact
        // clipped-keypad case: locking from Compose must rotate the panel back
        // to portrait on entry, and rotate it to landscape again on unlock.
        let from_compose = policy.lock_frame_transition(OrientationScreen::Compose);
        assert_eq!(from_compose.lock, Orientation::Portrait);
        assert_eq!(from_compose.restore, Orientation::Landscape);
        assert!(
            from_compose.requires_rotation(),
            "locking from Compose must rotate the panel: entry portrait -> exit landscape"
        );
    }

    #[test]
    fn tdeck_lock_presentation_never_rotates() {
        let policy = BoardOrientationPolicy::for_board(BoardId::TDeckPlus);
        assert_eq!(policy.lock_orientation(), Orientation::Landscape);

        for &screen in OrientationScreen::ALL {
            let transition = policy.lock_frame_transition(screen);
            assert_eq!(
                transition.lock,
                Orientation::Landscape,
                "T-Deck lock from {} must stay in the one landscape frame",
                screen.name()
            );
            assert_eq!(transition.restore, Orientation::Landscape);
            assert!(
                !transition.requires_rotation(),
                "T-Deck lock from {} must not ask the display to rotate",
                screen.name()
            );
            assert_eq!(
                policy.rotation_for(transition.lock),
                None,
                "T-Deck lock from {} must never resolve to a MADCTL switch",
                screen.name()
            );
        }
    }
}
