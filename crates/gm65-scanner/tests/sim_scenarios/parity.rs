//! One script, both drivers: the module must not be able to tell them
//! apart, and both must read the same codes.

use embassy_time::{with_timeout, Duration};
use gm65_scanner::sim::{HostFrame, VirtualGm65};
use gm65_scanner::{
    bench_baseline_settings, init_scanner_multi_baud, init_scanner_multi_baud_sync, Register,
    ScanPolicy, ScannerDriver, ScannerDriverSync,
};

/// What the module saw of the host.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    bauds: Vec<u32>,
    frames: Vec<HostFrame>,
    settings: u8,
    scan_enable: u8,
    missed_scans: u32,
    rejected_frames: u32,
}

/// What the host read.
#[derive(Debug, PartialEq, Eq)]
struct Read {
    codes: Vec<Vec<u8>>,
    stop_acknowledged: bool,
    baseline_written: bool,
    version: Option<u8>,
    timeout: Option<u8>,
}

fn seen(module: &VirtualGm65) -> Seen {
    Seen {
        bauds: module.host_bauds(),
        frames: module.host_frames(),
        settings: module.register(Register::Settings),
        scan_enable: module.register(Register::ScanEnable),
        missed_scans: module.missed_scans(),
        rejected_frames: module.rejected_frames(),
    }
}

fn through_async() -> (Seen, Read) {
    let module = VirtualGm65::at_baud(9600);
    let (mut scanner, _) = gm65_scanner::sim::run(init_scanner_multi_baud(module.host_uart()))
        .unwrap_or_else(|_| panic!("found"));
    gm65_scanner::sim::run(scanner.start_scanning(ScanPolicy::SilentContinuous)).unwrap();

    let mut codes = Vec::new();
    for code in [b"one".as_slice(), b"two".as_slice()] {
        assert!(module.scan(code));
        codes.push(gm65_scanner::sim::run(scanner.read_scan()).expect("a code"));
    }
    let stop_acknowledged = gm65_scanner::sim::run(scanner.stop_scan());
    let baseline_written =
        gm65_scanner::sim::run(scanner.set_scanner_settings(bench_baseline_settings()));
    let version = gm65_scanner::sim::run(scanner.get_setting(Register::Version));
    let timeout = gm65_scanner::sim::run(scanner.get_setting(Register::Timeout));
    // Stopped: the engine is off. A code presented now is missed, and a read
    // times out (100 virtual ms).
    assert!(!module.scan(b"after the stop"));
    assert!(gm65_scanner::sim::run(with_timeout(
        Duration::from_millis(100),
        scanner.read_scan()
    ))
    .is_err());
    let read = Read {
        codes,
        stop_acknowledged,
        baseline_written,
        version,
        timeout,
    };
    (seen(&module), read)
}

fn through_sync() -> (Seen, Read) {
    let module = VirtualGm65::at_baud(9600);
    let (mut scanner, _) = init_scanner_multi_baud_sync(module.host_uart().blocking())
        .unwrap_or_else(|_| panic!("found"));
    scanner
        .start_scanning(ScanPolicy::SilentContinuous)
        .unwrap();

    let mut codes = Vec::new();
    for code in [b"one".as_slice(), b"two".as_slice()] {
        assert!(module.scan(code));
        codes.push(scanner.try_read_scan().expect("a code"));
    }
    let stop_acknowledged = scanner.stop_scan();
    let baseline_written = scanner.set_scanner_settings(bench_baseline_settings());
    let version = scanner.get_setting(Register::Version);
    let timeout = scanner.get_setting(Register::Timeout);
    assert!(!module.scan(b"after the stop"));
    assert_eq!(scanner.try_read_scan(), None);
    let read = Read {
        codes,
        stop_acknowledged,
        baseline_written,
        version,
        timeout,
    };
    (seen(&module), read)
}

#[test]
fn both_drivers_talk_to_the_module_alike() {
    let (async_scanner, async_host) = through_async();
    let (sync_scanner, sync_host) = through_sync();
    assert_eq!(async_scanner, sync_scanner);
    assert_eq!(async_host, sync_host);
}

#[test]
fn the_script_did_what_it_says() {
    // Guards the comparison above from passing on two scripts that did nothing.
    let (seen, read) = through_sync();
    assert_eq!(seen.bauds, [9600, 115200]);
    assert_eq!(read.codes, [b"one".to_vec(), b"two".to_vec()]);
    assert!(read.stop_acknowledged);
    assert!(read.baseline_written);
    assert_eq!(read.version, Some(0x87));
    assert_eq!(read.timeout, Some(0x14));
    // Baseline is continuous mode (0x92), and the scan is stopped.
    assert_eq!(seen.settings, 0x92);
    assert_eq!(seen.scan_enable, 0x00);
    assert_eq!(seen.missed_scans, 1);
    assert_eq!(seen.rejected_frames, 0);
    // Init and the script, every frame of it: more than thirty.
    assert!(seen.frames.len() > 30, "{} frames", seen.frames.len());
}
