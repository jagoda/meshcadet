# Architecture Decision Records

| ADR | Title | Status |
|-----|-------|--------|
| [0001](0001-charter.md) | MeshCadet Charter | Accepted (2026-06-07) |
| [0002](0002-provisioning-wire-format.md) | Provisioning Wire Format | Accepted (2026-06-13) |
| [0003](0003-ui-toolkit.md) | UI Toolkit: Slint with SoftwareRenderer | Accepted (2026-06-13) |
| [0004](0004-release-architecture.md) | Release Architecture | Accepted (2026-07-11) |
| [0005](0005-firmware-core-extraction.md) | `firmware-core` Extraction | Accepted (2026-07-11) |
| [0006](0006-web-flasher.md) | Web Flasher: Version Selector Over a Same-Origin Mirror | Accepted (2026-07-11) |
| [0007](0007-provisioner-codec.md) | Web Provisioner Codec: Pure JS + Golden-Vector CI Guard | Accepted (2026-07-11) |
| [0008](0008-nondestructive-update-artifacts.md) | Non-Destructive Update Artifacts: App-Only Image + Layout Compatibility Gate | Accepted (2026-07-13) |
| [0009](0009-two-path-flasher.md) | Two-Path Web Flasher: Fresh Install vs Non-Destructive Upgrade | Accepted (2026-07-13) |
| [0010](0010-signal-meter.md) | Repeater Signal Meter: Hop-Gated RSSI, Max-With-Decay, Per-Screen Placement | Accepted (2026-07-13) |
| [0011](0011-unified-esptool-js-flasher.md) | Unified esptool-js Flasher: Fresh Install Drops `<esp-web-install-button>` | Accepted (2026-07-14) |
| [0012](0012-dispatcher-ui-task-split.md) | Dispatcher/UI Task Split: Radio on Core 0, UI on Core 1, Message Queues Across the Boundary | Accepted (2026-08-02) |
| [0013](0013-screen-lock-policy-layer.md) | Screen Lock: Policy/UI Layer, No Wire-Protocol Change | Accepted (2026-08-23) |
| [0014](0014-power-policy.md) | Power Policy: Invariants, Estimate Labelling, and the Light-Sleep/RX-Integrity Contract | Accepted (2026-08-23) |
| [0015](0015-region-scoping.md) | Region Scoping: Outbound-Only Transport-Code Scope, Provisioner/CLI-Only Config | Accepted (2026-10-22) |
| [0016](0016-board-abstraction.md) | Board Abstraction and Second-Board Support: Compile-Time Board Tables, Orthogonal Variants, and a T-Deck Parity Gate | Proposed (2026-11-26) |
| [0017](0017-power-off-and-deep-sleep.md) | Power-Off and Low-Power State: A Hardware Latch on One Board, Software Deep Sleep on the Other | Not planned (2026-11-29) |
| [0018](0018-heltec-ui-orientation.md) | Heltec V4 UI Architecture and Orientation Policy: Portrait by Default, Landscape Compose, Shared Components per Frame | Proposed (2026-11-28) |
| [0019](0019-multichannel-group-messaging.md) | Multi-Channel Group Messaging: Every Provisioned Channel Transmits and Decrypts, `primary` Becomes the Default Channel | Proposed (2026-11-29) |
| [0020](0020-device-config-backup.md) | Device Config Backup/Restore (`.mcbk`): Logical Format, Chunked Transfer, Journaled Boot-Apply | Accepted (2026-12-19) |

ADR-0001 is the project's founding charter: the design decisions made before
any code was written. Subsequent ADRs (UI toolkit choice, provisioning wire
format, storage layout, etc.) record later decisions as they were made.
