// SPDX-License-Identifier: GPL-3.0-only
//! Verdict logic for the ESP32-S3 flash-`.rodata`-mapping/PSRAM seam diagnostic.
//!
//! # What the seam is
//!
//! The S3 has ONE 32 MB data-bus window for external memory
//! (`SOC_EXTRAM_DATA_LOW..HIGH` = `0x3c000000..0x3e000000`), and the flash
//! `.rodata` mapping (DROM) lives inside it. `.flash.rodata` is placed after a
//! gap as big as `.flash.text` (the IROM pages own the shared MMU index space),
//! so at runtime the flash-`.rodata` mapping and the PSRAM heap are *adjacent
//! by construction*, with no guard page between them. `sections.ld.in`'s
//! `.ext_ram.dummy` computes that boundary at link time
//! (`ALIGN_UP(ORIGIN(extern_ram_seg) + (_rodata_reserved_end -
//! _flash_rodata_dummy_start), 0x10000)`), and `esp_mmu_map` hands out the
//! first PSRAM page from the address the runtime MMU allocator computed for
//! itself.
//!
//! When those two disagree the symptom is a `Double exception` whose
//! `EXCVADDR` is the seam address and whose register frame is the exception
//! handler's rather than the faulting code's — a dump that is nearly
//! uninterpretable. `firmware/src/board_pins.rs::psram_seam_report` therefore
//! logs the linker's numbers and actively probes the seam page at named boot
//! stages.
//!
//! # Why the verdict lives here
//!
//! The firmware crate cross-compiles and its `#[cfg(test)]` blocks never run
//! (see `docs/adr/0005-firmware-core-extraction.md`), so a verdict whose
//! correctness is only ever *observed on a boot log* is how the original one
//! shipped asserting a defect that was not there: on the first successful
//! Heltec boot, three separate stages logged
//!
//! ```text
//! linker_psram_base=0x3c4d0000 expected_base=0x3c4d0000 ... layout_ok=false
//! ```
//!
//! — the two *printed* values identical, the verdict `false`. The cause was
//! [`SeamLayout::layout_ok`]'s predecessor ANDing a **second, different**
//! question into the base-agreement verdict:
//!
//! ```text
//! let layout_ok = seam == expected_base && seam_end == seam;   // seam_end unprinted
//! ```
//!
//! `seam_end == seam` means "the app has no external-RAM statics". That is a
//! property of the *link*, not of the linker/MMU agreement, and it is a
//! supported configuration rather than a defect.
//!
//! That boot's own numbers say which operand failed. The probe block was
//! allocated at `0x3c4d0990` — exactly `linker_psram_base + 0x990` — and the
//! heap's first block is its region's start, so the linker's `_ext_ram_bss_end`
//! was `0x3c4d0990`: `.ext_ram.bss` held 0x990 bytes of external-RAM statics,
//! and the heap had been shifted past them. That is legitimate — `.ext_ram.bss`
//! can only be non-empty when `CONFIG_SPIRAM_ALLOW_BSS_SEG_EXTERNAL_MEMORY=y`
//! routes `extram_bss` to `extern_ram`
//! (`components/esp_system/app.lf`), and `esp_psram.c` then shifts the PSRAM
//! heap's `vaddr_start` by exactly `_ext_ram_bss_end - _ext_ram_bss_start`. The
//! seam address the linker computed — the one the MMU must agree with — does
//! not move. Because the failing operand was never printed, the log named two
//! identical numbers and the reader had no way to see which pair differed.
//!
//! [`SeamLayout::layout_ok`] therefore asserts only the real invariant, and
//! [`SeamLayout::describe`] prints **every** operand the verdict reads, so a
//! future mismatch can never again be invisible in the line that reports it.
//! The one thing the old conjunct was right about is kept, as
//! [`SeamDefect::InvertedExtRamBss`]: an inverted `[start, end)` pair means the
//! linker symbols themselves are unusable, and the heap would overlap the
//! reservation.

/// One MMU page — the granularity the runtime allocator hands PSRAM out at and
/// the alignment `.ext_ram.dummy` uses.
pub const SEAM_PAGE_BYTES: usize = 0x1_0000;

/// The three addresses the seam verdict is computed from.
///
/// - `linker_base` / `linker_end`: the linker's `_ext_ram_bss_start` /
///   `_ext_ram_bss_end` (`.ext_ram.bss`, i.e. where the linker put PSRAM).
/// - `expected_base`: where the runtime MMU allocator will hand out the first
///   PSRAM page, derived from `_rodata_reserved_end` by
///   [`SeamLayout::expected_base_from_rodata_end`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeamLayout {
    /// `_ext_ram_bss_start` — the linker's PSRAM base.
    pub linker_base: usize,
    /// `_ext_ram_bss_end` — the linker's end of `.ext_ram.bss`
    /// (equal to `linker_base` when the app carries no external-RAM statics).
    pub linker_end: usize,
    /// `ALIGN_UP(_rodata_reserved_end, 64K)` — the runtime MMU allocator's
    /// first PSRAM page.
    pub expected_base: usize,
}

/// The ways a [`SeamLayout`] can be wrong. Each variant names the operands it
/// compared, so the boot log's error line can state exactly which pair
/// disagreed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeamDefect {
    /// The linker's PSRAM base is not where the runtime MMU allocator will
    /// hand out its first page: a real linker/MMU disagreement.
    BaseMismatch {
        /// `_ext_ram_bss_start`.
        linker_base: usize,
        /// `ALIGN_UP(_rodata_reserved_end, 64K)`.
        expected_base: usize,
    },
    /// `_ext_ram_bss_end` is below `_ext_ram_bss_start`: the symbol pair is
    /// inverted, so the linker's own reservation is unusable.
    InvertedExtRamBss {
        /// `_ext_ram_bss_start`.
        linker_base: usize,
        /// `_ext_ram_bss_end`.
        linker_end: usize,
    },
}

impl SeamLayout {
    /// The runtime MMU allocator's first PSRAM page, from the linker's
    /// `_rodata_reserved_end`.
    ///
    /// This is `ALIGN_UP`, not `ALIGN_DOWN + one page`: `_rodata_reserved_end`
    /// is set immediately before a `. = ALIGN(4)` inside `.flash.rodata_noload`
    /// (`sections.ld.in`), so it is normally unaligned and both forms agree —
    /// but when it *is* already page-aligned, `.ext_ram.dummy`'s
    /// `. = ALIGN(0x10000)` leaves the seam on that very page. The old
    /// `(end & !0xffff) + 0x10000` form expected one page too high there and
    /// would have reported a false mismatch.
    pub const fn expected_base_from_rodata_end(rodata_end: usize) -> usize {
        (rodata_end + SEAM_PAGE_BYTES - 1) & !(SEAM_PAGE_BYTES - 1)
    }

    /// Bytes the linker placed in `.ext_ram.bss` ahead of the heap — `Some(0)`
    /// for the common case of no external-RAM statics, `None` when the pair is
    /// inverted (see [`SeamDefect::InvertedExtRamBss`]).
    ///
    /// A non-zero value is **not** a defect. It is only possible when
    /// `CONFIG_SPIRAM_ALLOW_BSS_SEG_EXTERNAL_MEMORY=y` (the option that routes
    /// `extram_bss` to `extern_ram`), and in that configuration `esp_psram.c`
    /// shifts the PSRAM heap's `vaddr_start` past exactly this many bytes. The
    /// seam address itself is unchanged, so the base-agreement verdict above is
    /// unaffected. It is reported so a build that gains external-RAM statics is
    /// visible in the boot log — and so this span can never again be mistaken
    /// for a linker/MMU disagreement.
    pub const fn ext_ram_bss_len(&self) -> Option<usize> {
        self.linker_end.checked_sub(self.linker_base)
    }

    /// Whether the linker's PSRAM base is the address the runtime MMU
    /// allocator will hand out first — the one invariant this diagnostic
    /// exists for.
    pub const fn base_agrees(&self) -> bool {
        self.linker_base == self.expected_base
    }

    /// The first thing wrong with this layout, if anything.
    pub const fn defect(&self) -> Option<SeamDefect> {
        if !self.base_agrees() {
            Some(SeamDefect::BaseMismatch {
                linker_base: self.linker_base,
                expected_base: self.expected_base,
            })
        } else if self.ext_ram_bss_len().is_none() {
            Some(SeamDefect::InvertedExtRamBss {
                linker_base: self.linker_base,
                linker_end: self.linker_end,
            })
        } else {
            None
        }
    }

    /// The seam verdict: `true` when the linker and the runtime MMU allocator
    /// agree about where PSRAM starts, and `.ext_ram.bss` is usable.
    pub const fn layout_ok(&self) -> bool {
        self.defect().is_none()
    }

    /// One line of `key=value` facts, **every operand of the verdict
    /// included**. Composed into the firmware's `psram seam[<stage>]:` log
    /// line so the reported numbers and the reported verdict can never again
    /// disagree without the disagreeing pair being visible.
    pub fn describe(&self) -> String {
        format!(
            "linker_psram_base=0x{:08x} linker_psram_end=0x{:08x} expected_base=0x{:08x} \
             ext_ram_bss=0x{:x}",
            self.linker_base,
            self.linker_end,
            self.expected_base,
            self.ext_ram_bss_len().unwrap_or(0),
        )
    }
}

impl SeamDefect {
    /// The boot-log error text, naming exactly the operands this defect
    /// compared.
    pub fn description(&self) -> String {
        match self {
            SeamDefect::BaseMismatch {
                linker_base,
                expected_base,
            } => format!(
                "linker PSRAM base (_ext_ram_bss_start) 0x{linker_base:08x} != \
                 ALIGN_UP(_rodata_reserved_end, 64K) 0x{expected_base:08x} — the linker's \
                 .ext_ram.dummy skip and the runtime MMU allocator disagree about where PSRAM \
                 starts"
            ),
            SeamDefect::InvertedExtRamBss {
                linker_base,
                linker_end,
            } => format!(
                "_ext_ram_bss_end 0x{linker_end:08x} is BELOW _ext_ram_bss_start \
                 0x{linker_base:08x} — the linker's .ext_ram.bss reservation is inverted, so the \
                 PSRAM heap would overlap it"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The healthy Heltec-shaped build: 33 IROM pages, rodata ending mid-page,
    /// no external-RAM statics. (Values from a real build's symbol table.)
    const HEALTHY: SeamLayout = SeamLayout {
        linker_base: 0x3c4d0000,
        linker_end: 0x3c4d0000,
        expected_base: 0x3c4d0000,
    };

    #[test]
    fn equal_bases_are_ok() {
        assert!(HEALTHY.base_agrees());
        assert_eq!(HEALTHY.ext_ram_bss_len(), Some(0));
        assert_eq!(HEALTHY.defect(), None);
        assert!(HEALTHY.layout_ok());
    }

    /// The shipped false negative: identical bases, non-empty `.ext_ram.bss`.
    /// The heap starts after the statics; the seam address is unchanged, so
    /// this layout is fine and must be reported as fine.
    #[test]
    fn non_empty_ext_ram_bss_with_equal_bases_is_ok() {
        let layout = SeamLayout {
            linker_end: 0x3c4d0010,
            ..HEALTHY
        };
        assert_eq!(layout.ext_ram_bss_len(), Some(0x10));
        assert_eq!(layout.defect(), None);
        assert!(
            layout.layout_ok(),
            "a non-empty .ext_ram.bss is a supported placement, not a linker/MMU disagreement"
        );
        assert!(layout.describe().contains("ext_ram_bss=0x10"));
    }

    /// The exact triple the first Heltec boot logged: equal bases, verdict
    /// `false`, and a probe block at `base + 0x990` — which is what identified
    /// the unprinted operand (`_ext_ram_bss_end = 0x3c4d0990`) as 0x990 bytes
    /// of `.ext_ram.bss`. It must now be `true`.
    #[test]
    fn the_logged_false_negative_is_now_ok() {
        let layout = SeamLayout {
            linker_base: 0x3c4d0000,
            linker_end: 0x3c4d0990,
            expected_base: 0x3c4d0000,
        };
        assert_eq!(layout.ext_ram_bss_len(), Some(0x990));
        assert_eq!(layout.defect(), None);
        assert!(
            layout.layout_ok(),
            "the seam was at 0x3c4d0000, exactly where the MMU handed out PSRAM"
        );
        let text = layout.describe();
        for needle in [
            "linker_psram_base=0x3c4d0000",
            "linker_psram_end=0x3c4d0990",
            "expected_base=0x3c4d0000",
            "ext_ram_bss=0x990",
        ] {
            assert!(
                text.contains(needle),
                "describe() missing {needle:?}: {text}"
            );
        }
    }

    /// A real linker/MMU disagreement: the linker thinks PSRAM starts one page
    /// below where the runtime allocator will hand it out. Must fail, and the
    /// message must name both operands with their values.
    #[test]
    fn differing_bases_are_a_defect() {
        let layout = SeamLayout {
            linker_base: 0x3c4c0000,
            linker_end: 0x3c4c0000,
            expected_base: 0x3c4d0000,
        };
        assert!(!layout.layout_ok());
        let defect = layout.defect().expect("differing bases must be a defect");
        assert_eq!(
            defect,
            SeamDefect::BaseMismatch {
                linker_base: 0x3c4c0000,
                expected_base: 0x3c4d0000,
            }
        );
        let text = defect.description();
        assert!(text.contains("0x3c4c0000"), "{text}");
        assert!(text.contains("0x3c4d0000"), "{text}");
        assert!(text.contains("_ext_ram_bss_start"), "{text}");
        assert!(text.contains("_rodata_reserved_end"), "{text}");
    }

    /// An inverted symbol pair is unusable regardless of the base: the heap
    /// would overlap the linker's own reservation.
    #[test]
    fn inverted_ext_ram_bss_is_a_defect() {
        let layout = SeamLayout {
            linker_base: 0x3c4d0000,
            linker_end: 0x3c4cfff0,
            expected_base: 0x3c4d0000,
        };
        assert_eq!(layout.ext_ram_bss_len(), None);
        assert!(!layout.layout_ok());
        let defect = layout.defect().expect("inverted span must be a defect");
        assert_eq!(
            defect,
            SeamDefect::InvertedExtRamBss {
                linker_base: 0x3c4d0000,
                linker_end: 0x3c4cfff0,
            }
        );
        let text = defect.description();
        assert!(text.contains("0x3c4cfff0"), "{text}");
        assert!(text.contains("BELOW"), "{text}");
    }

    /// The verdict must be driven by the base pair, never by the
    /// `.ext_ram.bss` span: same base, different spans, same verdict.
    #[test]
    fn verdict_tracks_the_base_pair_not_the_ext_ram_bss_span() {
        let spans = [0x0usize, 0x4, 0x100, 0x4000];
        for span in spans {
            let layout = SeamLayout {
                linker_end: HEALTHY.linker_base + span,
                ..HEALTHY
            };
            assert!(
                layout.layout_ok(),
                "span 0x{span:x} must not change the base verdict"
            );
        }
    }

    /// `ALIGN_UP`, and the aligned-input case the old `ALIGN_DOWN + 64K`
    /// formula got wrong (it expected one page too high, a false mismatch).
    #[test]
    fn expected_base_aligns_up_to_the_next_page() {
        // Real `_rodata_reserved_end` values from a Heltec and a T-Deck build.
        assert_eq!(
            SeamLayout::expected_base_from_rodata_end(0x3c4cd944),
            0x3c4d0000
        );
        assert_eq!(
            SeamLayout::expected_base_from_rodata_end(0x3c4bba8c),
            0x3c4c0000
        );
        // Already page-aligned: the seam is on that very page.
        assert_eq!(
            SeamLayout::expected_base_from_rodata_end(0x3c4d0000),
            0x3c4d0000
        );
        // One byte into a page rounds up to the next.
        assert_eq!(
            SeamLayout::expected_base_from_rodata_end(0x3c4d0001),
            0x3c4e0000
        );
    }

    /// Every operand the verdict reads appears in `describe()`, so a `false`
    /// verdict can never again be reported alongside only-matching numbers.
    #[test]
    fn describe_prints_every_operand() {
        let layout = SeamLayout {
            linker_base: 0x3c4c0000,
            linker_end: 0x3c4c0010,
            expected_base: 0x3c4d0000,
        };
        let text = layout.describe();
        for needle in [
            "linker_psram_base=0x3c4c0000",
            "linker_psram_end=0x3c4c0010",
            "expected_base=0x3c4d0000",
            "ext_ram_bss=0x10",
        ] {
            assert!(
                text.contains(needle),
                "describe() missing {needle:?}: {text}"
            );
        }
    }
}
