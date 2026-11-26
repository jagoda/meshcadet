// SPDX-License-Identifier: GPL-3.0-only
//! Internal helper for the golden-framebuffer gate: render ONE
//! `ui_sim` rig in its own process and print its hash record.
//!
//! `tests/golden_framebuffers.rs` spawns this binary once per rig because
//! Slint enforces a process-wide `Platform` singleton — twelve rigs cannot
//! be rendered in one process (see `ui_sim/src/lib.rs`'s module doc for the
//! same constraint on every other render entry point). Not intended for
//! human use; `cargo run -p ui_sim --bin <rig>_render` are the PNG-writing
//! deliverables.
//!
//! Usage: `golden_capture <rig-name>`; prints exactly one
//! tab-separated [`ui_sim::golden::RigRecord`] line on stdout.

fn main() {
    let mut args = std::env::args().skip(1);
    let rig = args.next().unwrap_or_else(|| {
        eprintln!(
            "usage: golden_capture <rig-name>\nknown rigs: {:?}",
            ui_sim::golden::RIGS
        );
        std::process::exit(2);
    });
    if let Some(extra) = args.next() {
        eprintln!("golden_capture: unexpected extra argument {extra:?}");
        std::process::exit(2);
    }

    let capture = ui_sim::golden::capture(&rig);
    let record = ui_sim::golden::RigRecord::from_capture(&rig, &capture);
    println!("{}", record.to_wire());
}
