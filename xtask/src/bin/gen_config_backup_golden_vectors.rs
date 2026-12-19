// SPDX-License-Identifier: GPL-3.0-only
//! `cargo run -p xtask --bin gen-config-backup-golden-vectors` — prints the
//! `.mcbk` config-backup golden-vector JSON to stdout. Consumed by
//! `site/provisioner/config-backup.conformance.test.mjs`.

fn main() {
    print!("{}", xtask::golden::config_backup_vectors_json());
}
