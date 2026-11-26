// SPDX-License-Identifier: GPL-3.0-only
//! Golden-framebuffer regression gate — the committed-pixel half of the
//! T-Deck UI regression gate.
//!
//! Renders all twelve gated `ui_sim` rigs (each in its own process; Slint
//! allows one `Platform` per process — see `ui_sim/src/golden.rs`'s module
//! doc) and compares a hash of each framebuffer against
//! `tests/golden/framebuffers.golden`. Runs as an ordinary integration
//! test, so `cargo test -p ui_sim` / `cargo test --workspace` picks it up
//! with no workflow change.
//!
//! # Updating the expectations
//!
//! Only when a pixel change is intentional:
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test -p ui_sim --test golden_framebuffers
//! ```
//!
//! A normal run NEVER writes the file: the write path is behind an exact
//! `UPDATE_GOLDEN=1` check and is otherwise unreachable. Commit the
//! resulting expectation diff alongside the markup change that caused it,
//! and regenerate the human-visible PNGs in a separate, reviewable commit
//! (this task deliberately does not touch any PNG).
//!
//! Paired with `xtask`'s `verify-screen-markup-drift` guard: this test
//! proves the rig's pixels did not change; that guard proves the rig's
//! markup is still a copy of the real firmware screen. Both are required to
//! claim the T-Deck screens are unchanged.

use std::fs;
use std::path::Path;

use ui_sim::golden::{capture_via_helper, RigRecord, GRID_COLS, GRID_ROWS, RIGS};

fn parse_golden_file(src: &str) -> Result<Vec<RigRecord>, String> {
    struct Pending {
        name: String,
        width: Option<u32>,
        height: Option<u32>,
        hash: Option<u64>,
        grid: Vec<u64>,
    }

    fn finish(pending: Option<Pending>, records: &mut Vec<RigRecord>) -> Result<(), String> {
        let Some(p) = pending else {
            return Ok(());
        };
        let width = p
            .width
            .ok_or_else(|| format!("[{}] missing `size = WxH`", p.name))?;
        let height = p
            .height
            .ok_or_else(|| format!("[{}] missing height", p.name))?;
        let hash = p
            .hash
            .ok_or_else(|| format!("[{}] missing `hash = ...`", p.name))?;
        if p.grid.len() != (GRID_COLS * GRID_ROWS) as usize {
            return Err(format!(
                "[{}] expected {} grid hashes, found {}",
                p.name,
                GRID_COLS * GRID_ROWS,
                p.grid.len()
            ));
        }
        records.push(RigRecord {
            name: p.name,
            width,
            height,
            hash,
            grid: p.grid,
        });
        Ok(())
    }

    let mut records: Vec<RigRecord> = Vec::new();
    let mut current: Option<Pending> = None;

    for (lineno, raw) in src.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            finish(current.take(), &mut records)?;
            current = Some(Pending {
                name: rest.trim().to_string(),
                width: None,
                height: None,
                hash: None,
                grid: Vec::new(),
            });
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "tests/golden/framebuffers.golden:{}: expected `key = value`, got {line:?}",
                lineno + 1
            ));
        };
        let key = key.trim();
        let value = value.trim();
        let Some(entry) = current.as_mut() else {
            return Err(format!(
                "tests/golden/framebuffers.golden:{}: `{key}` outside a [rig] section",
                lineno + 1
            ));
        };
        match key {
            "size" => {
                let (w, h) = value
                    .split_once('x')
                    .ok_or_else(|| format!("[{}] bad size {value:?}", entry.name))?;
                let w: u32 = w
                    .parse()
                    .map_err(|e| format!("[{}] bad width {value:?}: {e}", entry.name))?;
                let h: u32 = h
                    .parse()
                    .map_err(|e| format!("[{}] bad height {value:?}: {e}", entry.name))?;
                entry.width = Some(w);
                entry.height = Some(h);
            }
            "hash" => {
                let hash = u64::from_str_radix(value, 16)
                    .map_err(|e| format!("[{}] bad hash {value:?}: {e}", entry.name))?;
                entry.hash = Some(hash);
            }
            "grid" => {
                for cell in value.split_whitespace() {
                    let hash = u64::from_str_radix(cell, 16)
                        .map_err(|e| format!("[{}] bad grid hash {cell:?}: {e}", entry.name))?;
                    entry.grid.push(hash);
                }
            }
            other => {
                return Err(format!(
                    "tests/golden/framebuffers.golden:{}: unknown key {other:?}",
                    lineno + 1
                ))
            }
        }
    }
    finish(current, &mut records)?;
    Ok(records)
}

fn render_golden_file(records: &[RigRecord]) -> String {
    let mut out = String::new();
    out.push_str(
        "# ui_sim golden framebuffers — generated, do not edit by hand.\n\
         #\n\
         # Regenerate ONLY for an intentional pixel change:\n\
         #   UPDATE_GOLDEN=1 cargo test -p ui_sim --test golden_framebuffers\n\
         #\n\
         # `hash` = FNV-1a 64 over width, height, and every RGB565\n\
         #          pixel as a little-endian u16 (PNG encoding is NOT in this path).\n\
         # `grid` = FNV-1a 64 per 40x40-pixel block, 8 columns x 6 rows, row-major;\n\
         #          used to report a rough mismatch magnitude/location on failure.\n\
         #\n\
         # Commit this diff together with the markup change that caused it. The\n\
         # human-visible PNGs are regenerated separately.\n\
         \n",
    );
    for rec in records {
        out.push_str(&rec.to_golden_section());
        out.push('\n');
    }
    out
}

fn first_differing_block(expected: &RigRecord, actual: &RigRecord) -> Option<(u32, u32)> {
    let idx = expected
        .grid
        .iter()
        .zip(actual.grid.iter())
        .position(|(e, a)| e != a)?;
    let col = idx as u32 % GRID_COLS;
    let row = idx as u32 / GRID_COLS;
    let block_w = actual.width.div_ceil(GRID_COLS);
    let block_h = actual.height.div_ceil(GRID_ROWS);
    Some((col * block_w, row * block_h))
}

fn describe_mismatch(expected: &RigRecord, actual: &RigRecord) -> String {
    if expected.width != actual.width || expected.height != actual.height {
        return format!(
            "frame size changed: expected {}x{}, actual {}x{}",
            expected.width, expected.height, actual.width, actual.height
        );
    }
    let differing = expected
        .grid
        .iter()
        .zip(actual.grid.iter())
        .filter(|(e, a)| e != a)
        .count();
    let location = match first_differing_block(expected, actual) {
        Some((x, y)) => format!(", first differing block at x={x}, y={y}"),
        None => String::new(),
    };
    let block_w = actual.width.div_ceil(GRID_COLS);
    let block_h = actual.height.div_ceil(GRID_ROWS);
    format!(
        "expected hash {:016x}, actual hash {:016x}\n  rough mismatch magnitude: {} of {} \
         ({}x{} px) blocks differ{location}",
        expected.hash,
        actual.hash,
        differing,
        GRID_COLS * GRID_ROWS,
        block_w,
        block_h,
    )
}

#[test]
fn golden_framebuffers_match() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let golden_path = manifest_dir.join("tests/golden/framebuffers.golden");
    let helper = env!("CARGO_BIN_EXE_golden_capture");
    let update = std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1");

    // Each rig must render in its own process (one Slint `Platform` per
    // process), so this test drives the internal `golden_capture` helper
    // once per rig rather than constructing the frames inline.
    let actual: Vec<RigRecord> = RIGS
        .iter()
        .map(|rig| {
            capture_via_helper(helper, rig)
                .unwrap_or_else(|e| panic!("golden capture failed for rig {rig:?}: {e}"))
        })
        .collect();

    if update {
        let rendered = render_golden_file(&actual);
        let tmp = golden_path.with_extension("golden.tmp");
        fs::create_dir_all(golden_path.parent().unwrap()).expect("create tests/golden dir");
        fs::write(&tmp, &rendered).expect("write temporary golden file");
        fs::rename(&tmp, &golden_path).expect("replace golden file");
        eprintln!(
            "UPDATE_GOLDEN=1: wrote {} ({} rigs). Review the diff and commit it with the \
             markup change that caused it — a normal `cargo test` never rewrites this file.",
            golden_path.display(),
            actual.len()
        );
        return;
    }

    let src = fs::read_to_string(&golden_path).unwrap_or_else(|e| {
        panic!(
            "cannot read {}: {e}\nThe golden expectations file is missing. If this is a \
             fresh clone, it should be committed; to (re)generate it deliberately run:\n  \
             UPDATE_GOLDEN=1 cargo test -p ui_sim --test golden_framebuffers",
            golden_path.display()
        )
    });
    let expected = parse_golden_file(&src)
        .unwrap_or_else(|e| panic!("{} is malformed: {e}", golden_path.display()));

    let mut failures: Vec<String> = Vec::new();

    for rec in &expected {
        if !RIGS.contains(&rec.name.as_str()) {
            failures.push(format!(
                "rig `{}` is in the golden file but not in ui_sim::golden::RIGS — remove the \
                 stale section or restore the rig",
                rec.name
            ));
        }
    }
    for rig in RIGS {
        let Some(exp) = expected.iter().find(|r| r.name == *rig) else {
            failures.push(format!(
                "no golden expectation for rig `{rig}` — run UPDATE_GOLDEN=1 to add it"
            ));
            continue;
        };
        let act = actual
            .iter()
            .find(|r| r.name == *rig)
            .expect("actual record for every rig in RIGS");
        if exp != act {
            failures.push(format!(
                "rig `{rig}`: {}\n  if this pixel change is intentional: \
                 UPDATE_GOLDEN=1 cargo test -p ui_sim --test golden_framebuffers \
                 (and regenerate the human-visible PNGs separately)",
                describe_mismatch(exp, act)
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "\n\tgolden-framebuffer gate FAILED ({} of {} rigs):\n\n{}\n",
        failures.len(),
        RIGS.len(),
        failures
            .iter()
            .map(|f| format!("  - {f}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    );
}
