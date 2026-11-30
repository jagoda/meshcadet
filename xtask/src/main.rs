// SPDX-License-Identifier: GPL-3.0-only
//! `cargo run -p xtask --bin xtask` — human-runnable entry point for the
//! host-side static
//! checks over `firmware/`, a crate whose own `#[cfg(test)]` blocks are
//! type-checked but never executed (`harness = false`):
//!
//! - **verify-glyphs** — every (codepoint, font-size) pair used in a screen's or
//!   shared Slint component's literal is registered and rasterised (see
//!   `xtask::check`'s doc).
//! - **verify-ui-event-parity** — the room-post notification-surface contract
//!   in `UiRuntime::handle_event` (see `xtask::ui_event_parity`'s doc).
//! - **verify-font-table-counts** — each `gen_emoji_font.c` `#define N_*`
//!   matches its paired array's real element count (see
//!   `xtask::font_table_count_mismatches`'s doc).
//! - **verify-emoji-render-subset** — every `protocol::emoji::EMOJI_TABLE`
//!   (picker) codepoint is present in `gen_emoji_font.c`'s renderable set,
//!   `EMOJI_CPS ∪ RENDER_EXTRA_CPS` (see `xtask::emoji_table_subset_mismatches`'s
//!   doc and the crate's module doc, "The picker/render split").
//! - **verify-room-session-erase** — `admin_server.rs`'s `ADD_ROOM`/`DEL_ROOM`
//!   arms erase the room's dedicated NVS session store (see
//!   `xtask::room_session_erase`'s doc).
//! - **verify-reflood-cadence-decoupling** — the room keep-alive scheduler's
//!   re-flood-login branch gates on its own, backed-off cadence rather than
//!   the route-direct keep-alive's drain/routine one (see
//!   `xtask::room_reflood_cadence`'s doc).
//! - **verify-room-post-history-timestamp** — the room-post send path's
//!   local outbound-echo history entry is sourced from the trusted wall
//!   clock, never the room's wire nonce (see
//!   `xtask::room_post_history_timestamp`'s doc).
//! - **verify-room-closer-failed-notification** — `main.rs`'s keep-alive-
//!   stall-invalidation call site of `note_closer_failed()` raises
//!   `UiEvent::RoomDrainComplete` whenever it returns `Some(Aggregate)` (see
//!   `xtask::room_aggregate_notification::check_closer_failed_wiring`'s doc).
//! - **verify-room-watermark-persist** — every
//!   `<room>.session.record_sent_timestamp(..)` call site in
//!   `firmware/src/main.rs`, enumerated by shape rather than a fixed list,
//!   is followed by a `save_room_session` for that same room (see
//!   `xtask::room_watermark_persist`'s doc).
//! - **verify-room-drain-window-periodic-reeval** — the room keep-alive
//!   scheduler's periodic, event-independent drain-window re-evaluation
//!   (`RoomSyncPhase::on_scheduler_tick`) is wired in unconditionally, before
//!   the re-flood branch, and raises `UiEvent::RoomDrainComplete` on a
//!   force-close (see `xtask::room_drain_window_periodic_reeval`'s doc).
//! - **verify-reflood-reset-requires-route** — `apply_room_login_outcome`
//!   only resets the reflood backoff epoch when a route is actually known,
//!   never on "a login reply arrived" alone (see
//!   `xtask::room_reflood_reset_requires_route`'s doc).
//! - **verify-lock-gate** — `UiRuntime::step()`'s keyboard/trackball input
//!   blocks check `self.locked` before any branch that reads
//!   `self.active_screen` directly, so the screen-lock overlay's retained
//!   underlying screen never leaks input while locked (see
//!   `xtask::lock_gate`'s doc).
//! - **verify-lock-integrity-fixes** — deep-review pass 1's F2 (`trip_lock`
//!   fails CLOSED on a `LockScreen::new()` construction failure) and F1
//!   (`FRAME_SET_LOCK_PIN` live-forwards a `UiEvent::LockPinChanged` to the
//!   UI thread instead of only taking effect at the next boot) — see
//!   `xtask::lock_integrity_fixes`'s doc.
//! - **verify-power-provenance** — ADR-0014 D2's estimate-labelling rule,
//!   mechanized: every power-current figure (`mA`/`µA`/`uA`) anywhere under
//!   `docs/` carries one of the three D2 provenance tags
//!   (`[DATASHEET]`/`[ESTIMATE]`/`[MEASURED]`) nearby (see
//!   `xtask::power_provenance`'s doc).
//! - **verify-render-asleep-gate** — `UiRuntime::step()`'s render section
//!   never reaches `render_if_needed` without `render_gate(self.screen_asleep)`
//!   guarding it first (meshcadet-power-optimization Phase 5 — see
//!   `xtask::render_asleep_gate`'s doc).
//! - **verify-pm-apb-lock-gate** — every SPI2 transaction the radio driver
//!   issues, and the GPS driver's whole UART ACTIVE window, is bracketed by
//!   an `ESP_PM_APB_FREQ_MAX` lock acquire/release pair (meshcadet-power-
//!   optimization Phase 7 — see `xtask::pm_apb_lock_gate`'s doc).
//! - **verify-slint-thread-affinity** — no file under `firmware/src/`
//!   outside the `firmware/src/ui/`/`firmware/src/ui_task.rs` boundary names
//!   `UiRuntime`, `slint::`, or `i_slint*` (ADR-0012 R8 — see
//!   `xtask::slint_thread_affinity`'s doc).
//! - **verify-ci-filter-coverage** — every root Cargo workspace member is
//!   explicitly wired into `.github/workflows/ci.yml`'s `changes` job path
//!   filter, under `full:` or `host:` (see `xtask::ci_filter_coverage`'s
//!   doc).
//!
//! All also run as `cargo test`s. That used to be unconditionally "what CI
//! actually gates on" and this binary a mere convenience for a human's
//! quick manual re-check — it no longer is: `.github/workflows/ci.yml`'s
//! `firmware` job runs `cargo run -p xtask --bin xtask` directly (not
//! `cargo test`) as its own CI gate on firmware-only PRs, precisely because
//! the `test` job (where these run as `#[test]`s) is skipped for those
//! diffs. Believing this binary was purely a manual convenience — the exact
//! belief this doc comment stated — is what let that firmware-only-PR gap
//! open in the first place (deep-review pass 3 F4). Treat every check
//! above as CI-gating either way: via `cargo test` on a host/full-lane PR,
//! or via this binary directly on a firmware-only one. It runs every check
//! in the battery and reports all of them before exiting, rather than
//! short-circuiting on the first — a full pass (manual or CI) should
//! surface everything in one go.
//!
//! One maintenance command is also NOT part of the default battery:
//!
//! - **regen-wire-vectors** — regenerates the checked-in upstream conformance
//!   fixtures from a read-only MeshCore checkout (never the network). See
//!   `xtask::wire_vectors` and `docs/upstream-conformance.md`. Run with:
//!   `cargo run -p xtask --bin xtask -- regen-wire-vectors --upstream <path> --tag <tag>`.
//!
//! One check is deliberately NOT part of that default battery and is NOT a
//! `cargo test`, because it needs the `esp` cross-toolchain and takes
//! minutes rather than milliseconds — it must be named explicitly:
//!
//! - **verify-partition-budget** — recomputes the actual firmware app-image
//!   size from a fresh release build and diffs it against the committed
//!   baseline, failing loudly past a drift threshold (see
//!   `xtask::partition_budget`'s doc). Run with:
//!   `cargo run -p xtask --bin xtask -- verify-partition-budget`.
//!
//! One command reads a BUILT artifact rather than checked-in source, so it
//! also has to be named explicitly (there is no binary to scan during a plain
//! `cargo test`):
//!
//! - **verify-app-desc** — reads the `esp_app_desc_t` embedded in a built app
//!   or merged `.bin` and fails unless its static `version` field is the
//!   expected per-board slug (see `xtask::app_desc`'s doc; wired into CI's
//!   firmware job, the per-board build scripts, and
//!   `firmware/release-container/build.sh`). Name the board rather than the
//!   bare slug so the expectation comes from one matrix —
//!   `xtask::board_slug::BOARD_BUILDS` — instead of a literal per call site.
//!   Run with:
//!   `cargo run -p xtask --bin xtask -- verify-app-desc --bin <path> --board <name>`,
//!   or `--expect <slug>` to state the slug explicitly.
//!
//! One check guards the sdkconfig files that produce those slugs, so an
//! omission fails before a build starts rather than at the descriptor gate
//! afterwards:
//!
//! - **verify-board-slugs** — the per-board matrix (`xtask::board_slug`): every
//!   board's sdkconfig stack (base file, then its overlay, later files winning)
//!   must resolve to that board's slug, every overlay must state its own
//!   `CONFIG_APP_PROJECT_VER` rather than inherit the base file's, and every
//!   checked-in overlay must be claimed by the matrix. Runs in the default
//!   battery below and standalone — `firmware/release-container/build.sh` calls
//!   it before building — as well as as a `cargo test`.
//!
//! One check guards the PSRAM half of those same sdkconfig files, so a
//! from-clean target directory cannot resolve `# CONFIG_SPIRAM is not set` and
//! fail later at LINK time:
//!
//! - **verify-sdkconfig-psram** — `xtask::sdkconfig_psram`: every board's
//!   resolved sdkconfig stack must state `CONFIG_SPIRAM=y` (and the bus mode
//!   that board's hardware actually has), and no defaults file may rely on the
//!   pre-ESP-IDF-5 `CONFIG_ESP32S3_SPIRAM_SUPPORT` spelling, whose only effect
//!   is kconfgen's deprecated-option rename. Runs in the default battery
//!   below, as a `cargo test`, and as `check-all-features.sh`'s preflight;
//!   dispatched alone it prints the board → PSRAM-mode matrix.

use std::process::ExitCode;

fn main() -> ExitCode {
    let repo_root = xtask::repo_root_from_manifest_dir();
    let args: Vec<String> = std::env::args().collect();

    // `regen-wire-vectors` is a maintenance command, not a guard: it reads an
    // upstream MeshCore checkout the caller supplies (never the network) and
    // rewrites the checked-in conformance fixtures. Dispatch it alone so a
    // plain `cargo run -p xtask --bin xtask` still runs the full guard
    // battery, and so a missing/mistyped upstream path fails with a usage
    // error instead of a page of static-guard output.
    if let Some(pos) = args.iter().position(|a| a == "regen-wire-vectors") {
        let mut upstream = None;
        let mut tag = None;
        let mut rest = args[pos + 1..].iter();
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "--upstream" => upstream = rest.next().cloned(),
                "--tag" => tag = rest.next().cloned(),
                other => {
                    eprintln!("xtask regen-wire-vectors: unexpected argument {other:?}");
                    return ExitCode::FAILURE;
                }
            }
        }
        let (Some(upstream), Some(tag)) = (upstream, tag) else {
            eprintln!(
                "usage: cargo run -p xtask --bin xtask -- regen-wire-vectors \
                 --upstream <MeshCore-checkout> --tag <companion-vX.Y.Z>"
            );
            return ExitCode::FAILURE;
        };
        return match xtask::wire_vectors::regen(&repo_root, std::path::Path::new(&upstream), &tag) {
            Ok(path) => {
                println!(
                    "xtask regen-wire-vectors: OK — wrote {} from {} ({tag})",
                    path.display(),
                    upstream
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("xtask regen-wire-vectors: FAILED — {e}");
                ExitCode::FAILURE
            }
        };
    }

    // `verify-app-desc` cannot join the static battery below: it needs a
    // built app/merged image, which no `cargo test` produces. Dispatch it
    // alone so the required `--bin` argument and the board selector get a
    // usage error instead of a page of source-scan output. The expected slug
    // is looked up in `xtask::board_slug::BOARD_BUILDS` by `--board <name>`,
    // so a call site cannot drift from the matrix; `--expect <slug>` states it
    // explicitly (same field, no matrix lookup).
    if let Some(pos) = args.iter().position(|a| a == "verify-app-desc") {
        let mut bin = None;
        let mut expect = None;
        let mut board = None;
        let mut rest = args[pos + 1..].iter();
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "--bin" => bin = rest.next().cloned(),
                "--expect" => expect = rest.next().cloned(),
                "--board" => board = rest.next().cloned(),
                other => {
                    eprintln!("xtask verify-app-desc: unexpected argument {other:?}");
                    return ExitCode::FAILURE;
                }
            }
        }
        let (Some(bin), true) = (bin, expect.is_some() ^ board.is_some()) else {
            eprintln!(
                "usage: cargo run -p xtask --bin xtask -- verify-app-desc \
                 --bin <app-or-merged.bin> --board <{}>\n\
                 (or --expect <board-slug> to state the expected slug explicitly)",
                xtask::board_slug::BOARD_BUILDS
                    .iter()
                    .map(|b| b.name)
                    .collect::<Vec<_>>()
                    .join("|"),
            );
            return ExitCode::FAILURE;
        };
        let (expected, source) = match (expect, board) {
            (Some(slug), None) => (slug, "--expect".to_string()),
            (None, Some(name)) => match xtask::board_slug::build_named(&name) {
                Some(build) => (
                    build.slug.to_string(),
                    format!("xtask::board_slug matrix, board {:?}", build.name),
                ),
                None => {
                    eprintln!(
                        "xtask verify-app-desc: unknown board {name:?} — known boards: {}",
                        xtask::board_slug::BOARD_BUILDS
                            .iter()
                            .map(|b| b.name)
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                    return ExitCode::FAILURE;
                }
            },
            // Excluded by the `^` above.
            _ => unreachable!("exactly one of --expect/--board is present"),
        };
        let bytes = match std::fs::read(&bin) {
            Ok(bytes) => bytes,
            Err(e) => {
                eprintln!("xtask verify-app-desc: FAILED — could not read {bin}: {e}");
                return ExitCode::FAILURE;
            }
        };
        return match xtask::app_desc::verify(&bytes, &expected) {
            Ok((offset, desc)) => {
                println!(
                    "xtask verify-app-desc: OK — {bin}: esp_app_desc.version = {:?} \
                     (project {:?}, descriptor at {offset:#x}; expected {expected:?} from {source})",
                    desc.version, desc.project_name
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("xtask verify-app-desc: FAILED — {bin}: {e}");
                ExitCode::FAILURE
            }
        };
    }

    // `verify-board-slugs` is host-only and static, but dispatched alone so the
    // release container can run it as its own fast preflight (and so a human
    // can print the whole board→slug matrix without the rest of the battery).
    if args.iter().any(|a| a == "verify-board-slugs") {
        return verify_board_slugs(&repo_root);
    }

    // `verify-sdkconfig-psram` is the PSRAM half of the same static sdkconfig
    // guard (see `xtask::sdkconfig_psram`). Dispatched alone for the same
    // reason — `firmware/check-all-features.sh` runs it as a preflight before
    // spending minutes on a cross-compile.
    if args.iter().any(|a| a == "verify-sdkconfig-psram") {
        return verify_sdkconfig_psram(&repo_root);
    }

    // `verify-partition-budget` requires the `esp` cross-toolchain and a
    // multi-minute release build (see xtask::partition_budget's module doc
    // for why it can't just join the battery below) — dispatch it alone,
    // rather than unconditionally running it on every plain `cargo run -p
    // xtask --bin xtask`, which would break on any machine without that
    // toolchain bootstrapped.
    if std::env::args().any(|a| a == "verify-partition-budget") {
        return match xtask::partition_budget::check(&repo_root) {
            Ok(report) => {
                if report.over_threshold {
                    eprintln!(
                        "xtask verify-partition-budget: FAILED — {}",
                        report.summary()
                    );
                    ExitCode::FAILURE
                } else {
                    println!("xtask verify-partition-budget: OK — {}", report.summary());
                    ExitCode::SUCCESS
                }
            }
            Err(e) => {
                eprintln!("xtask verify-partition-budget: ERROR — {e}");
                ExitCode::FAILURE
            }
        };
    }

    let mut ok = true;

    let glyph = xtask::check(&repo_root);
    if glyph.is_empty() {
        println!("xtask verify-glyphs: OK — every (codepoint, size) used in firmware/src/ui/screens/*.rs and firmware/src/ui/*.slint is covered.");
    } else {
        ok = false;
        eprintln!(
            "xtask verify-glyphs: FAILED — {} violation(s):",
            glyph.len()
        );
        for v in &glyph {
            eprintln!("  - {v}");
        }
    }

    let parity = xtask::ui_event_parity::check(&repo_root);
    if parity.is_empty() {
        println!(
            "xtask verify-ui-event-parity: OK — {}'s room notification-surface contract holds.",
            xtask::ui_event_parity::UI_MOD_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-ui-event-parity: FAILED — {} violation(s):",
            parity.len()
        );
        for v in &parity {
            eprintln!("  - {v}");
        }
    }

    let count_mismatches =
        xtask::font_table_count_mismatches(&repo_root.join("firmware/gen_emoji_font.c"));
    if count_mismatches.is_empty() {
        println!(
            "xtask verify-font-table-counts: OK — every gen_emoji_font.c #define N_* matches its paired array's element count."
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-font-table-counts: FAILED — {} mismatch(es):",
            count_mismatches.len()
        );
        for m in &count_mismatches {
            eprintln!("  - {m}");
        }
    }

    let subset_mismatches =
        xtask::emoji_table_subset_mismatches(&repo_root.join("firmware/gen_emoji_font.c"));
    if subset_mismatches.is_empty() {
        println!(
            "xtask verify-emoji-render-subset: OK — every protocol::emoji::EMOJI_TABLE codepoint \
             is present in gen_emoji_font.c's EMOJI_CPS ∪ RENDER_EXTRA_CPS."
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-emoji-render-subset: FAILED — {} violation(s):",
            subset_mismatches.len()
        );
        for v in &subset_mismatches {
            eprintln!("  - {v}");
        }
    }

    let session_erase = xtask::room_session_erase::check(&repo_root);
    if session_erase.is_empty() {
        println!(
            "xtask verify-room-session-erase: OK — {}'s ADD_ROOM/DEL_ROOM arms erase the \
             dedicated room session store.",
            xtask::room_session_erase::ADMIN_SERVER_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-room-session-erase: FAILED — {} violation(s):",
            session_erase.len()
        );
        for v in &session_erase {
            eprintln!("  - {v}");
        }
    }

    let reflood_cadence = xtask::room_reflood_cadence::check(&repo_root);
    if reflood_cadence.is_empty() {
        println!(
            "xtask verify-reflood-cadence-decoupling: OK — {}'s re-flood-login branch stays on its own cadence.",
            xtask::room_reflood_cadence::MAIN_RS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-reflood-cadence-decoupling: FAILED — {} violation(s):",
            reflood_cadence.len()
        );
        for v in &reflood_cadence {
            eprintln!("  - {v}");
        }
    }

    let aggregate_notification = xtask::room_aggregate_notification::check(&repo_root);
    if aggregate_notification.is_empty() {
        println!(
            "xtask verify-room-aggregate-notification: OK — {}'s `RoomNotification::Aggregate` \
             arm raises `UiEvent::RoomDrainComplete`.",
            xtask::room_aggregate_notification::MAIN_RS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-room-aggregate-notification: FAILED — {} violation(s):",
            aggregate_notification.len()
        );
        for v in &aggregate_notification {
            eprintln!("  - {v}");
        }
    }

    let closer_failed_notification =
        xtask::room_aggregate_notification::check_closer_failed_wiring(&repo_root);
    if closer_failed_notification.is_empty() {
        println!(
            "xtask verify-room-closer-failed-notification: OK — {}'s `note_closer_failed()` \
             call site raises `UiEvent::RoomDrainComplete` when it returns `Some(Aggregate)`.",
            xtask::room_aggregate_notification::MAIN_RS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-room-closer-failed-notification: FAILED — {} violation(s):",
            closer_failed_notification.len()
        );
        for v in &closer_failed_notification {
            eprintln!("  - {v}");
        }
    }

    let history_ts = xtask::room_post_history_timestamp::check(&repo_root);
    if history_ts.is_empty() {
        println!(
            "xtask verify-room-post-history-timestamp: OK — {}'s room-post local outbound echo \
             is sourced from the trusted wall clock, never the wire nonce.",
            xtask::room_post_history_timestamp::MAIN_RS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-room-post-history-timestamp: FAILED — {} violation(s):",
            history_ts.len()
        );
        for v in &history_ts {
            eprintln!("  - {v}");
        }
    }

    let watermark_persist = xtask::room_watermark_persist::check(&repo_root);
    if watermark_persist.is_empty() {
        println!(
            "xtask verify-room-watermark-persist: OK — every `record_sent_timestamp` call site \
             in {} is followed by a `save_room_session` for the same room.",
            xtask::room_watermark_persist::MAIN_RS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-room-watermark-persist: FAILED — {} violation(s):",
            watermark_persist.len()
        );
        for v in &watermark_persist {
            eprintln!("  - {v}");
        }
    }

    let periodic_reeval = xtask::room_drain_window_periodic_reeval::check(&repo_root);
    if periodic_reeval.is_empty() {
        println!(
            "xtask verify-room-drain-window-periodic-reeval: OK — {}'s scheduler loop \
             re-evaluates the drain-window stall bound on its own periodic tick and raises \
             `UiEvent::RoomDrainComplete` on a force-close.",
            xtask::room_drain_window_periodic_reeval::MAIN_RS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-room-drain-window-periodic-reeval: FAILED — {} violation(s):",
            periodic_reeval.len()
        );
        for v in &periodic_reeval {
            eprintln!("  - {v}");
        }
    }

    let reflood_reset_route_gated = xtask::room_reflood_reset_requires_route::check(&repo_root);
    if reflood_reset_route_gated.is_empty() {
        println!(
            "xtask verify-reflood-reset-requires-route: OK — {}'s `apply_room_login_outcome` \
             only resets the reflood backoff epoch when a route is actually known.",
            xtask::room_reflood_reset_requires_route::MAIN_RS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-reflood-reset-requires-route: FAILED — {} violation(s):",
            reflood_reset_route_gated.len()
        );
        for v in &reflood_reset_route_gated {
            eprintln!("  - {v}");
        }
    }

    let lock_gate = xtask::lock_gate::check(&repo_root);
    if lock_gate.is_empty() {
        println!(
            "xtask verify-lock-gate: OK — {}'s keyboard/trackball input blocks gate on \
             `self.locked` before any active-screen-dependent branch, and its splash/pending-nav/\
             deferred-nav dispatches cannot construct a screen over the lock overlay.",
            xtask::lock_gate::UI_MOD_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-lock-gate: FAILED — {} violation(s):",
            lock_gate.len()
        );
        for v in &lock_gate {
            eprintln!("  - {v}");
        }
    }

    let lock_integrity_fixes = xtask::lock_integrity_fixes::check(&repo_root);
    if lock_integrity_fixes.is_empty() {
        println!(
            "xtask verify-lock-integrity-fixes: OK — trip_lock fails closed (F2), \
             FRAME_SET_LOCK_PIN live-forwards to the UI thread (F1), and unlock rebuilds the \
             retained screen before restoring its frame (F4)."
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-lock-integrity-fixes: FAILED — {} violation(s):",
            lock_integrity_fixes.len()
        );
        for v in &lock_integrity_fixes {
            eprintln!("  - {v}");
        }
    }

    let power_provenance = xtask::power_provenance::check(&repo_root);
    if power_provenance.is_empty() {
        println!(
            "xtask verify-power-provenance: OK — every power-current figure under docs/ \
             carries a [DATASHEET]/[ESTIMATE]/[MEASURED] provenance tag nearby (ADR-0014 D2)."
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-power-provenance: FAILED — {} violation(s):",
            power_provenance.len()
        );
        for v in &power_provenance {
            eprintln!("  - {v}");
        }
    }

    let render_asleep_gate = xtask::render_asleep_gate::check(&repo_root);
    if render_asleep_gate.is_empty() {
        println!(
            "xtask verify-render-asleep-gate: OK — {}'s render section is gated on \
             `render_gate(self.screen_asleep)` before `render_if_needed`.",
            xtask::render_asleep_gate::UI_MOD_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-render-asleep-gate: FAILED — {} violation(s):",
            render_asleep_gate.len()
        );
        for v in &render_asleep_gate {
            eprintln!("  - {v}");
        }
    }

    let pm_apb_lock_gate = xtask::pm_apb_lock_gate::check(&repo_root);
    if pm_apb_lock_gate.is_empty() {
        println!(
            "xtask verify-pm-apb-lock-gate: OK — the radio's two SPI2 funnel points \
             (write_cmd/spi_transfer, {}) and the GPS ACTIVE window ({}) are bracketed by an \
             ESP_PM_APB_FREQ_MAX lock. This does NOT cover the ST7789 display controller, which \
             also shares SPI2, nor the GT911/keyboard I2C or LEDC backlight timer — see ADR-0014 \
             D4.3/D8 for why that coverage is deliberately partial.",
            xtask::pm_apb_lock_gate::RADIO_REL_PATH,
            xtask::pm_apb_lock_gate::GPS_REL_PATH
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-pm-apb-lock-gate: FAILED — {} violation(s):",
            pm_apb_lock_gate.len()
        );
        for v in &pm_apb_lock_gate {
            eprintln!("  - {v}");
        }
    }

    let slint_thread_affinity = xtask::slint_thread_affinity::check(&repo_root);
    if slint_thread_affinity.is_empty() {
        println!(
            "xtask verify-slint-thread-affinity: OK — no file outside firmware/src/ui/ or \
             firmware/src/ui_task.rs names UiRuntime, slint::, or i_slint* (ADR-0012 R8)."
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-slint-thread-affinity: FAILED — {} violation(s):",
            slint_thread_affinity.len()
        );
        for v in &slint_thread_affinity {
            eprintln!("  - {v}");
        }
    }

    let ci_filter_coverage = xtask::ci_filter_coverage::check(&repo_root);
    if ci_filter_coverage.is_empty() {
        println!(
            "xtask verify-ci-filter-coverage: OK — every root Cargo workspace member has an \
             explicit entry in ci.yml's `full:`/`host:` path filter."
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-ci-filter-coverage: FAILED — {} violation(s):",
            ci_filter_coverage.len()
        );
        for v in &ci_filter_coverage {
            eprintln!("  - {v}");
        }
    }

    let screen_markup_drift = xtask::screen_markup_drift::check(&repo_root);
    if screen_markup_drift.is_empty() {
        println!(
            "xtask verify-screen-markup-drift: OK — every ui_sim full-markup rig matches its \
             firmware screen under the documented substitutions."
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-screen-markup-drift: FAILED — {} violation(s):",
            screen_markup_drift.len()
        );
        for v in &screen_markup_drift {
            eprintln!("  - {v}");
        }
    }

    let board_slugs = xtask::board_slug::check(&repo_root);
    if board_slugs.is_empty() {
        println!(
            "xtask verify-board-slugs: OK — every board build's sdkconfig stack embeds its own \
             board slug, and every checked-in overlay states CONFIG_APP_PROJECT_VER itself ({}).",
            xtask::board_slug::BOARD_BUILDS
                .iter()
                .map(|b| format!("{}={}", b.name, b.slug))
                .collect::<Vec<_>>()
                .join(", "),
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-board-slugs: FAILED — {} violation(s):",
            board_slugs.len()
        );
        for v in &board_slugs {
            eprintln!("  - {v}");
        }
    }

    let sdkconfig_psram = xtask::sdkconfig_psram::check(&repo_root);
    if sdkconfig_psram.is_empty() {
        println!(
            "xtask verify-sdkconfig-psram: OK — every board's sdkconfig stack resolves \
             CONFIG_SPIRAM=y with the PSRAM mode its board table declares, and no defaults file \
             relies on the legacy CONFIG_ESP32S3_SPIRAM_SUPPORT spelling ({}).",
            xtask::board_slug::BOARD_BUILDS
                .iter()
                .map(|b| format!("{}={}", b.name, b.psram.label()))
                .collect::<Vec<_>>()
                .join(", "),
        );
    } else {
        ok = false;
        eprintln!(
            "xtask verify-sdkconfig-psram: FAILED — {} violation(s):",
            sdkconfig_psram.len()
        );
        for v in &sdkconfig_psram {
            eprintln!("  - {v}");
        }
    }

    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `verify-board-slugs`, dispatched alone: print the board→slug matrix and the
/// sdkconfig stack each board is built with, then the guard's verdict.
fn verify_board_slugs(repo_root: &std::path::Path) -> ExitCode {
    println!("xtask verify-board-slugs: board → slug matrix (xtask::board_slug::BOARD_BUILDS)");
    for build in xtask::board_slug::BOARD_BUILDS {
        let stack = match build.overlay {
            Some(overlay) => format!(
                "{} + {}/{overlay}",
                xtask::board_slug::BASE_DEFAULTS_REL,
                xtask::board_slug::OVERLAY_DIR_REL,
            ),
            None => xtask::board_slug::BASE_DEFAULTS_REL.to_string(),
        };
        println!(
            "  {:<13} feature={:<16} slug={:<11} sdkconfig={stack}",
            build.name,
            build.cargo_feature.unwrap_or("(default)"),
            build.slug,
        );
    }

    let violations = xtask::board_slug::check(repo_root);
    if violations.is_empty() {
        println!(
            "xtask verify-board-slugs: OK — every overlay states its own CONFIG_APP_PROJECT_VER \
             and every board's resolved sdkconfig stack embeds its own slug."
        );
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "xtask verify-board-slugs: FAILED — {} violation(s):",
            violations.len()
        );
        for v in &violations {
            eprintln!("  - {v}");
        }
        ExitCode::FAILURE
    }
}

/// `verify-sdkconfig-psram`, dispatched alone: print each board build's
/// resolved PSRAM stack, then the guard's verdict.
fn verify_sdkconfig_psram(repo_root: &std::path::Path) -> ExitCode {
    println!(
        "xtask verify-sdkconfig-psram: board → PSRAM mode matrix \
         (xtask::board_slug::BOARD_BUILDS' `psram` field)"
    );
    for build in xtask::board_slug::BOARD_BUILDS {
        let stack = match build.overlay {
            Some(overlay) => format!(
                "{} + {}/{overlay}",
                xtask::board_slug::BASE_DEFAULTS_REL,
                xtask::board_slug::OVERLAY_DIR_REL,
            ),
            None => xtask::board_slug::BASE_DEFAULTS_REL.to_string(),
        };
        println!(
            "  {:<13} feature={:<16} psram={:<6} sdkconfig={stack}",
            build.name,
            build.cargo_feature.unwrap_or("(default)"),
            build.psram.label(),
        );
    }

    let violations = xtask::sdkconfig_psram::check(repo_root);
    if violations.is_empty() {
        println!(
            "xtask verify-sdkconfig-psram: OK — every board's sdkconfig stack states \
             CONFIG_SPIRAM=y plus its own PSRAM bus mode, and none relies on the legacy \
             CONFIG_ESP32S3_SPIRAM_SUPPORT spelling."
        );
        ExitCode::SUCCESS
    } else {
        eprintln!(
            "xtask verify-sdkconfig-psram: FAILED — {} violation(s):",
            violations.len()
        );
        for v in &violations {
            eprintln!("  - {v}");
        }
        ExitCode::FAILURE
    }
}
