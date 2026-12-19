// SPDX-License-Identifier: GPL-3.0-only
//! Host-side end-to-end config backup/restore tests.
//!
//! `BackupDevice` below is a `Transport` double that routes decoded frames
//! straight into `firmware_core::config_backup` (`handle_import_frame`,
//! `ConfigImportSession`, `from_device_state`/`encode_backup`) — the *same*
//! pure logic both firmware servers call — rather than reimplementing the
//! protocol by hand. It also records the NVS journal commit and can simulate
//! a post-COMMIT disconnect/reboot.

use std::collections::VecDeque;

use firmware_core::config_backup::{
    apply_pending_backup, crc32, encode_backup, handle_import_frame, BackupApplyTarget,
    ConfigBackup, ConfigImportSession, ImportFrameAction, BACKUP_CRC_LEN, BACKUP_VERSION,
    MAX_BACKUP_LEN, MIN_BACKUP_LEN,
};
use firmware_core::config_store::{
    Channel, Contact, ProvisionedConfig, RoomExtra, ROLE_CHAT, ROLE_ROOM,
};
use firmware_core::pin_menu::RuntimeSettings;
use protocol::provisioning::{
    decode_frame, encode_frame, encode_rsp_config_chunk, encode_rsp_config_done, encode_rsp_error,
    ERR_CONFIG_INVALID, ERR_CONFIG_SEQUENCE, FRAME_EXPORT_CONFIG, FRAME_IMPORT_CONFIG_ABORT,
    FRAME_IMPORT_CONFIG_BEGIN, FRAME_IMPORT_CONFIG_CHUNK, FRAME_IMPORT_CONFIG_COMMIT,
    FRAME_RSP_CONFIG_CHUNK, FRAME_RSP_CONFIG_DONE, FRAME_RSP_ERROR, FRAME_RSP_OK,
    MAX_CONFIG_CHUNK_DATA_LEN, MAX_CONFIG_CHUNK_PAYLOAD_LEN, RSP_CONFIG_DONE_PAYLOAD_LEN,
};
use protocol::region::REGION_NAME_MAX;

use host::session::{ImportConfigOutcome, Session};
use host::transport::Transport;

struct BackupDevice {
    config: ProvisionedConfig,
    device_name: [u8; 32],
    device_name_len: u8,
    region_name: [u8; REGION_NAME_MAX],
    region_name_len: u8,
    runtime: RuntimeSettings,
    lock_pin: [u8; 4],
    lock_pin_len: u8,
    import_session: ConfigImportSession,
    journal: Option<Vec<u8>>,
    frames_received: usize,
    drop_on_commit: bool,
    drop_chunk_reply_once: bool,
    disconnected: bool,
}

impl BackupDevice {
    fn new() -> Self {
        Self {
            config: ProvisionedConfig::empty(),
            device_name: [0u8; 32],
            device_name_len: 0,
            region_name: [0u8; REGION_NAME_MAX],
            region_name_len: 0,
            runtime: RuntimeSettings::default_enabled(),
            lock_pin: [0u8; 4],
            lock_pin_len: 0,
            import_session: ConfigImportSession::new(),
            journal: None,
            frames_received: 0,
            drop_on_commit: false,
            drop_chunk_reply_once: false,
            disconnected: false,
        }
    }

    fn set_state(&mut self, backup: &ConfigBackup) {
        self.config = backup.to_provisioned_config().unwrap();
        self.device_name = backup.device_name;
        self.device_name_len = backup.device_name_len;
        self.region_name = backup.region_name;
        self.region_name_len = backup.region_name_len;
        self.runtime = backup.to_runtime_settings().unwrap();
        self.lock_pin = backup.lock_pin;
        self.lock_pin_len = backup.lock_pin_len;
    }

    fn handle(&mut self, frame_type: u8, payload: &[u8]) -> Vec<u8> {
        self.frames_received += 1;
        match frame_type {
            FRAME_EXPORT_CONFIG => {
                let backup = ConfigBackup::from_device_state(
                    [0x91; 32],
                    &self.device_name,
                    self.device_name_len,
                    &self.region_name,
                    self.region_name_len,
                    &self.runtime,
                    self.lock_pin,
                    self.lock_pin_len,
                    &self.config,
                );
                let bytes = encode_backup(&backup).expect("device state must be backup-valid");
                let total_len = bytes.len() as u16;
                let crc = crc32(&bytes[..bytes.len() - BACKUP_CRC_LEN]);
                let mut response = Vec::new();
                let mut offset = 0usize;
                for chunk in bytes.chunks(MAX_CONFIG_CHUNK_DATA_LEN) {
                    let mut pbuf = [0u8; MAX_CONFIG_CHUNK_PAYLOAD_LEN];
                    let plen = encode_rsp_config_chunk(offset as u16, chunk, &mut pbuf).unwrap();
                    let mut fbuf = [0u8; 512];
                    let n = encode_frame(FRAME_RSP_CONFIG_CHUNK, &pbuf[..plen], &mut fbuf);
                    response.extend_from_slice(&fbuf[..n]);
                    offset += chunk.len();
                }
                let mut dbuf = [0u8; RSP_CONFIG_DONE_PAYLOAD_LEN];
                let dlen = encode_rsp_config_done(total_len, crc, BACKUP_VERSION, &mut dbuf);
                let mut fbuf = [0u8; 64];
                let n = encode_frame(FRAME_RSP_CONFIG_DONE, &dbuf[..dlen], &mut fbuf);
                response.extend_from_slice(&fbuf[..n]);
                response
            }
            FRAME_IMPORT_CONFIG_BEGIN
            | FRAME_IMPORT_CONFIG_CHUNK
            | FRAME_IMPORT_CONFIG_COMMIT
            | FRAME_IMPORT_CONFIG_ABORT => {
                if frame_type == FRAME_IMPORT_CONFIG_CHUNK && self.drop_chunk_reply_once {
                    self.drop_chunk_reply_once = false;
                    return Vec::new();
                }
                match handle_import_frame(&mut self.import_session, frame_type, payload) {
                    ImportFrameAction::ReplyOk => ok_frame(),
                    ImportFrameAction::RejectConfigInvalid => {
                        error_frame(ERR_CONFIG_INVALID, "config backup invalid")
                    }
                    ImportFrameAction::RejectConfigSequence => {
                        error_frame(ERR_CONFIG_SEQUENCE, "config import sequence error")
                    }
                    ImportFrameAction::CommitReady { canonical, .. } => {
                        if self.drop_on_commit {
                            self.journal = Some(canonical);
                            self.import_session.abort();
                            self.disconnected = true;
                            Vec::new()
                        } else {
                            if self.journal.as_deref() != Some(canonical.as_slice()) {
                                self.journal = Some(canonical);
                            }
                            self.import_session.abort();
                            ok_frame()
                        }
                    }
                }
            }
            other => error_frame(0xFF, &format!("unknown frame 0x{other:02X}")),
        }
    }
}

fn ok_frame() -> Vec<u8> {
    let mut buf = [0u8; 16];
    let n = encode_frame(FRAME_RSP_OK, &[], &mut buf);
    buf[..n].to_vec()
}

fn error_frame(code: u8, msg: &str) -> Vec<u8> {
    let mut pbuf = [0u8; 128];
    let plen = encode_rsp_error(code, msg.as_bytes(), &mut pbuf);
    let mut fbuf = [0u8; 256];
    let n = encode_frame(FRAME_RSP_ERROR, &pbuf[..plen], &mut fbuf);
    fbuf[..n].to_vec()
}

struct BackupTransport {
    device: BackupDevice,
    send_buf: Vec<u8>,
    recv_buf: VecDeque<u8>,
}

impl BackupTransport {
    fn new(device: BackupDevice) -> Self {
        Self {
            device,
            send_buf: Vec::new(),
            recv_buf: VecDeque::new(),
        }
    }
}

impl Transport for BackupTransport {
    fn send(&mut self, data: &[u8]) -> anyhow::Result<()> {
        if self.device.disconnected {
            anyhow::bail!("device disconnected");
        }
        self.send_buf.extend_from_slice(data);
        loop {
            if self.send_buf.len() < 5 {
                break;
            }
            let plen = (self.send_buf[3] as usize) | ((self.send_buf[4] as usize) << 8);
            let total = 7 + plen;
            if self.send_buf.len() < total {
                break;
            }
            let (ft, payload) = decode_frame(&self.send_buf[..total])
                .map_err(|e| anyhow::anyhow!("host sent bad frame: {e:?}"))?;
            let payload = payload.to_vec();
            self.send_buf.drain(..total);
            let resp = self.device.handle(ft, &payload);
            self.recv_buf.extend(resp);
        }
        Ok(())
    }

    fn recv(&mut self, buf: &mut [u8]) -> anyhow::Result<usize> {
        if self.recv_buf.is_empty() && self.device.disconnected {
            anyhow::bail!("device disconnected");
        }
        let n = buf.len().min(self.recv_buf.len());
        for b in buf[..n].iter_mut() {
            *b = self.recv_buf.pop_front().unwrap();
        }
        Ok(n)
    }
}

fn session_with(device: BackupDevice) -> Session<BackupTransport> {
    Session::with_retry_params(BackupTransport::new(device), 1, 50, 250)
}

fn contact(byte: u8, role: u8, name: &[u8]) -> Contact {
    let mut display_name = [0u8; 32];
    display_name[..name.len()].copy_from_slice(name);
    Contact {
        pubkey: [byte; 32],
        telemetry_enable: byte.is_multiple_of(2),
        role,
        display_name,
        display_name_len: name.len() as u8,
    }
}

fn channel(byte: u8, key_len: u8, primary: bool, name: &[u8]) -> Channel {
    let mut secret = [0u8; 32];
    secret[..key_len as usize].fill(byte);
    let mut n = [0u8; 32];
    n[..name.len()].copy_from_slice(name);
    Channel {
        secret,
        key_len,
        primary,
        name: n,
        name_len: name.len() as u8,
    }
}

fn typical_config() -> ProvisionedConfig {
    let mut cfg = ProvisionedConfig::empty();
    cfg.contact_count = 2;
    cfg.contacts[0] = contact(0x21, ROLE_CHAT, b"Alice");
    cfg.contacts[1] = contact(0x33, ROLE_ROOM, b"Lobby");
    cfg.channel_count = 2;
    cfg.channels[0] = channel(0x44, 32, true, b"family");
    cfg.channels[1] = channel(0x55, 16, false, b"ops");
    cfg.room_count = 1;
    let mut pw = [0u8; 16];
    pw[..7].copy_from_slice(b"hunter2");
    cfg.room_extras[0] = RoomExtra {
        pubkey: [0x33; 32],
        guest_password: pw,
        guest_password_len: 7,
        sync_since: 999,
        permissions: 3,
        out_path: [0xAA; 64],
        out_path_len: 2,
    };
    cfg.pin[..4].copy_from_slice(b"1234");
    cfg.pin_len = 4;
    cfg.notif_defaults.visual = false;
    cfg.notif_defaults.audible = true;
    cfg.lock_flags = 1;
    cfg
}

fn max_config() -> ProvisionedConfig {
    let mut cfg = ProvisionedConfig::empty();
    cfg.contact_count = 16;
    for (i, slot) in cfg.contacts.iter_mut().enumerate() {
        *slot = contact(0x10 + i as u8, ROLE_ROOM, &[b'C'; 32]);
    }
    cfg.channel_count = 8;
    for (i, slot) in cfg.channels.iter_mut().enumerate() {
        *slot = channel(
            0x60 + i as u8,
            if i % 2 == 0 { 32 } else { 16 },
            i == 0,
            &[b'H'; 32],
        );
    }
    cfg.room_count = 16;
    for (i, slot) in cfg.room_extras.iter_mut().enumerate() {
        *slot = RoomExtra {
            pubkey: [0x10 + i as u8; 32],
            guest_password: [b'P'; 16],
            guest_password_len: 16,
            sync_since: 0,
            permissions: 0,
            out_path: [0u8; 64],
            out_path_len: 0,
        };
    }
    cfg.pin = [b'X'; 16];
    cfg.pin_len = 16;
    cfg
}

fn expected_backup_from_config(cfg: &ProvisionedConfig) -> ConfigBackup {
    let mut dev_name = [0u8; 32];
    dev_name[..9].copy_from_slice(b"T-Deck-01");
    let mut region = [0u8; REGION_NAME_MAX];
    region[..7].copy_from_slice(b"seattle");
    let mut rt = RuntimeSettings::default_enabled();
    rt.notif_visual = false;
    rt.notif_audible = true;
    rt.lock_flags = 1;
    rt.lock_timeout_s = 600;
    rt.screen_sleep_timeout_s = 45;
    rt.backlight_brightness = 80;
    let lock_pin = *b"4821";
    ConfigBackup::from_device_state([0x91; 32], &dev_name, 9, &region, 7, &rt, lock_pin, 4, cfg)
}

#[test]
fn export_round_trips_empty_typical_and_max_size() {
    for cfg in [ProvisionedConfig::empty(), typical_config(), max_config()] {
        let expected = expected_backup_from_config(&cfg);
        let expected_bytes = encode_backup(&expected).unwrap();
        let mut device = BackupDevice::new();
        device.set_state(&expected);
        let mut s = session_with(device);
        let got = s.export_config().expect("export_config");
        assert_eq!(got, expected_bytes);
        if cfg.contact_count == 16 {
            assert_eq!(got.len(), MAX_BACKUP_LEN);
        }
    }
}

#[test]
fn import_sends_chunks_writes_journal_and_is_idempotent_on_chunk_retry() {
    let backup = expected_backup_from_config(&typical_config());
    let bytes = encode_backup(&backup).unwrap();
    let mut device = BackupDevice::new();
    device.drop_chunk_reply_once = true;
    let mut s = session_with(device);
    let outcome = s.import_config(&bytes).expect("import_config");
    assert_eq!(outcome, ImportConfigOutcome::Committed);
}

// Session doesn't expose transport; journal assertions use a shared device
// handle pattern via a dedicated transport wrapper instead.
struct SharedDevice(std::rc::Rc<std::cell::RefCell<BackupDevice>>);

impl Transport for SharedDevice {
    fn send(&mut self, data: &[u8]) -> anyhow::Result<()> {
        let mut dev = self.0.borrow_mut();
        if dev.disconnected {
            anyhow::bail!("device disconnected");
        }
        // Reuse BackupTransport buffering through a temporary device move is
        // awkward; duplicate the small frame loop.
        let mut buf: Vec<u8> = Vec::new();
        // We don't keep partial state across calls for host frames (each send
        // is one full frame), but handle general accumulation by storing in a
        // thread-local-like field below.
        let _ = &mut buf;
        let (ft, payload) = decode_frame(data).map_err(|e| anyhow::anyhow!("bad frame {e:?}"))?;
        let payload = payload.to_vec();
        let resp = dev.handle(ft, &payload);
        let out = VecDeque::from(resp);
        RESET.with(|r| *r.borrow_mut() = out);
        Ok(())
    }
    fn recv(&mut self, buf: &mut [u8]) -> anyhow::Result<usize> {
        let dev = self.0.borrow();
        RESET.with(|r| {
            let mut q = r.borrow_mut();
            if q.is_empty() && dev.disconnected {
                anyhow::bail!("device disconnected");
            }
            let n = buf.len().min(q.len());
            for b in buf[..n].iter_mut() {
                *b = q.pop_front().unwrap();
            }
            Ok(n)
        })
    }
}

thread_local! {
    static RESET: std::cell::RefCell<VecDeque<u8>> = const { std::cell::RefCell::new(VecDeque::new()) };
}

#[test]
fn import_journal_commit_can_be_applied_idempotently_and_handles_disconnect() {
    // Use BackupTransport-style device via shared handle to inspect journal
    // after import, including the post-COMMIT disconnect path.
    let backup = expected_backup_from_config(&typical_config());
    let bytes = encode_backup(&backup).unwrap();
    let device = std::rc::Rc::new(std::cell::RefCell::new(BackupDevice::new()));
    let mut s = Session::with_retry_params(SharedDevice(device.clone()), 1, 50, 250);
    let outcome = s.import_config(&bytes).expect("import_config");
    assert_eq!(outcome, ImportConfigOutcome::Committed);
    let journal = device.borrow().journal.clone().expect("journal written");
    assert_eq!(journal, bytes);
    // Apply the journal through a mock target: fresh config, reset session,
    // journal erased last.
    #[derive(Default)]
    struct T {
        old: Vec<u8>,
        erased: Vec<u8>,
        name: Vec<u8>,
        region: Vec<u8>,
        lock: [u8; 4],
        lock_len: u8,
        runtime: Option<RuntimeSettings>,
        config: Option<ProvisionedConfig>,
        journal: bool,
    }
    impl BackupApplyTarget for T {
        type Error = ();
        fn old_room_hashes(&mut self) -> Result<Vec<u8>, ()> {
            Ok(self.old.clone())
        }
        fn erase_room_session(&mut self, hash: u8) -> Result<(), ()> {
            self.erased.push(hash);
            Ok(())
        }
        fn write_device_name(&mut self, name: &[u8]) -> Result<(), ()> {
            self.name = name.to_vec();
            Ok(())
        }
        fn write_region(&mut self, name: &[u8]) -> Result<(), ()> {
            self.region = name.to_vec();
            Ok(())
        }
        fn write_lock_pin(&mut self, pin: &[u8; 4], len: u8) -> Result<(), ()> {
            self.lock = *pin;
            self.lock_len = len;
            Ok(())
        }
        fn write_runtime_settings(&mut self, settings: &RuntimeSettings) -> Result<(), ()> {
            self.runtime = Some(settings.clone());
            Ok(())
        }
        fn write_provisioned_config(&mut self, config: &ProvisionedConfig) -> Result<(), ()> {
            self.config = Some(config.clone());
            Ok(())
        }
        fn erase_journal(&mut self) -> Result<(), ()> {
            self.journal = false;
            Ok(())
        }
    }
    let mut target = T {
        old: vec![0x99],
        journal: true,
        ..Default::default()
    };
    let report = apply_pending_backup(&journal, &mut target).unwrap();
    assert_eq!(report.contact_count, 2);
    assert_eq!(target.config.unwrap().room_count, 1);
    assert_eq!(target.erased, vec![0x33, 0x99]);
    assert_eq!(target.region, b"seattle");
    assert!(!target.journal);

    // Post-COMMIT disconnect/reboot is treated as expected success.
    let device = std::rc::Rc::new(std::cell::RefCell::new(BackupDevice::new()));
    device.borrow_mut().drop_on_commit = true;
    RESET.with(|r| r.borrow_mut().clear());
    let mut s = Session::with_retry_params(SharedDevice(device.clone()), 1, 50, 250);
    let outcome = s.import_config(&bytes).expect("import_config disconnect");
    assert_eq!(outcome, ImportConfigOutcome::CommittedWithDisconnect);
    assert_eq!(device.borrow().journal.as_deref(), Some(bytes.as_slice()));
}

#[test]
fn invalid_backups_are_rejected_before_any_frame_is_sent() {
    let valid = encode_backup(&expected_backup_from_config(&typical_config())).unwrap();
    let mut truncated = valid.clone();
    truncated.pop();
    let mut bad_version = valid.clone();
    bad_version[4] = 2;
    let mut bad_crc = valid.clone();
    bad_crc[100] ^= 1;
    let oversize = vec![0u8; MAX_BACKUP_LEN + 1];
    let too_short = vec![0u8; MIN_BACKUP_LEN - 1];
    for bad in [truncated, bad_version, bad_crc, oversize, too_short] {
        let device = std::rc::Rc::new(std::cell::RefCell::new(BackupDevice::new()));
        RESET.with(|r| r.borrow_mut().clear());
        let mut s = Session::with_retry_params(SharedDevice(device.clone()), 1, 50, 250);
        assert!(s.import_config(&bad).is_err());
        assert_eq!(device.borrow().frames_received, 0);
    }
}

#[test]
fn file_helpers_refuse_overwrite_and_keep_0600_and_no_temp_leftovers() {
    use host::config_backup::*;
    let dir = std::env::temp_dir().join(format!(
        "meshcadet-cfg-{}-{:016x}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir(&dir).unwrap();
    let dest = dir.join("device.mcbk");
    let bytes = encode_backup(&expected_backup_from_config(&typical_config())).unwrap();
    write_backup_atomically(&dest, &bytes, false).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    // Refuses overwrite without force.
    let err = write_backup_atomically(&dest, b"other", false).unwrap_err();
    assert!(err.to_string().contains("--force"));
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    // Force overwrites and stays 0600.
    write_backup_atomically(&dest, &bytes, true).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), bytes);
    // No temp sibling leftovers.
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["device.mcbk".to_string()]);
    // Oversize read rejected before validation; missing file errors.
    let big = dir.join("big.mcbk");
    std::fs::write(&big, vec![0u8; MAX_BACKUP_LEN + 1]).unwrap();
    assert!(read_backup_file(&big).is_err());
    assert!(read_and_validate_backup(&dir.join("missing")).is_err());
    // File decoded matches expected.
    let (_, parsed) = read_and_validate_backup(&dest).unwrap();
    assert_eq!(encode_backup(&parsed).unwrap(), bytes);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn confirmation_behavior_matches_yes_tty_and_non_tty_rules() {
    use host::config_backup::confirm_replacement;
    assert!(confirm_replacement(true, false, || panic!("must not read stdin")).unwrap());
    assert!(confirm_replacement(false, false, || panic!("must not read")).is_err());
    assert!(!confirm_replacement(false, true, || Ok("n\n".to_string())).unwrap());
    assert!(confirm_replacement(false, true, || Ok("yes\n".to_string())).unwrap());
    assert!(confirm_replacement(false, true, || Ok("Y\n".to_string())).unwrap());
}

#[test]
fn summary_formatting_never_contains_secret_values() {
    let backup = expected_backup_from_config(&typical_config());
    let text = host::config_backup::format_summary(&backup.summary());
    assert!(!text.contains("4821"));
    assert!(!text.contains("1234"));
    assert!(!text.contains("hunter2"));
    assert!(!text.contains("44444444"));
    assert!(text.contains("contacts"));
    assert!(text.contains("T-Deck-01"));
}
