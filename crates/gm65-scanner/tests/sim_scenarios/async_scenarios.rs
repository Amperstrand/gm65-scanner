//! Scenarios through the async driver (`Gm65ScannerAsync`) on the virtual
//! module.

use std::time::Instant;

use embassy_time::{with_timeout, Duration};
use embedded_io_async::ErrorKind;
use gm65_scanner::sim::{self, HostUart, ReplyMode, VirtualClock, VirtualGm65};
use gm65_scanner::{
    init_scanner_multi_baud, Gm65BaudRate, Gm65ScannerAsync, Register, ScanPolicy, ScannerDriver,
    ScannerError, ScannerModel, ScannerState,
};

use super::support::{bring_up, find, success_response, too_long_code};

/// Virtual milliseconds since `before`.
fn elapsed_ms(before: Duration) -> u64 {
    (VirtualClock::now() - before).as_millis()
}

// ------------------------------------------------------------------------
// Bring-up at every baud the ladder tries
// ------------------------------------------------------------------------

#[test]
fn a_module_at_115200_is_found_at_once() {
    let module = VirtualGm65::at_baud(115200);
    let (scanner, model) = find(&module);
    assert_eq!(model, ScannerModel::Gm65);
    assert_eq!(scanner.state(), ScannerState::Ready);
    // The host never left its operating baud.
    assert!(module.host_bauds().is_empty());
    assert_eq!(module.baud(), 115200);
    // The init sequence wrote its configuration, and saved it.
    assert_eq!(module.register(Register::Settings), 0x91);
    assert_eq!(module.register(Register::Timeout), 0x14);
    assert_eq!(module.saved_register(Register::Settings), 0x91);
}

#[test]
fn the_module_sees_the_host_walk_the_ladder() {
    // Absent: every rung is tried, then the host is put back.
    let module = VirtualGm65::absent();
    let _ = sim::run(init_scanner_multi_baud(module.host_uart()))
        .err()
        .expect("nothing answers");
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
    assert_eq!(module.host_baud(), 115200);

    // At the factory rate: one rung, then back up to operating baud.
    let module = VirtualGm65::at_baud(9600);
    let _ = find(&module);
    assert_eq!(module.host_bauds(), [9600, 115200]);

    // At the second rung.
    let module = VirtualGm65::at_baud(57600);
    let _ = find(&module);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);

    // At operating baud: no rung at all.
    let module = VirtualGm65::at_baud(115200);
    let _ = find(&module);
    assert!(module.host_bauds().is_empty());
}

#[test]
fn a_module_left_at_9600_is_found_and_moved_to_115200() {
    let module = VirtualGm65::at_baud(9600);
    let mut scanner = bring_up(&module);
    assert_eq!(module.host_bauds(), [9600, 115200]);
    assert_eq!(module.baud(), 115200);
    assert_eq!(
        module.settings().read_mode,
        gm65_scanner::ReadMode::Continuous
    );
    module.scan(b"found");
    assert_eq!(sim::run(scanner.read_scan()), Some(b"found".to_vec()));
}

#[test]
fn a_module_left_at_57600_is_found_and_reads() {
    // The ladder tries 57600 (`driver/baud.rs`); any module that answers the
    // GM65 register protocol there is moved to 115200 and reported as a GM65.
    let module = VirtualGm65::at_baud(57600);
    let mut scanner = bring_up(&module);
    assert_eq!(scanner.status().model, ScannerModel::Gm65);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
    module.scan(b"found");
    assert_eq!(sim::run(scanner.read_scan()), Some(b"found".to_vec()));
}

#[test]
fn a_module_answering_gm65_registers_at_57600_is_reported_as_gm65() {
    // Finding #121: baud rate does not identify the model. In specter-diy
    // (`src/hosts/qr.py`), M3Y speaks its own ASCII protocol (`5A 00 ... A5`)
    // and only supports 9600/57600, whereas GM65 speaks binary register frames
    // (`7E 00 ... AB CD`) and supports 57600 (code 0x03) as well as 9600 and
    // 115200. This crate speaks only the GM65 register protocol, so a module
    // that answers the ladder at 57600 and switches to 115200 is a GM65.
    let module = VirtualGm65::at_baud(57600);
    let (_, model) = find(&module);
    assert_eq!(model, ScannerModel::Gm65);
    assert_eq!(module.baud(), 115200);
}

#[test]
fn a_firmware_that_needs_the_raw_mode_fix_gets_it() {
    let module = VirtualGm65::at_baud(115200);
    module.set_version(0x69);
    let _ = find(&module);
    assert_eq!(module.register(Register::RawMode), 0x08);
}

// ------------------------------------------------------------------------
// Nothing answers
// ------------------------------------------------------------------------

#[test]
fn an_absent_module_is_not_detected_in_bounded_virtual_time() {
    let module = VirtualGm65::absent();
    let before = VirtualClock::now();
    let started = Instant::now();
    let outcome = sim::run(init_scanner_multi_baud(module.host_uart()));
    assert_eq!(
        outcome.err().expect("nothing answers").error,
        ScannerError::NotDetected
    );
    // Three inits (115200, 9600, 57600). Each is two 50 ms drains, then a
    // command that times out after 2 s: 3 x 2100 ms.
    assert_eq!(elapsed_ms(before), 6300);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
    // Six virtual seconds, and no real ones.
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn a_module_that_goes_away_times_out_in_virtual_time_only() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    module.set_present(false);
    let before = VirtualClock::now();
    assert_eq!(sim::run(scanner.get_setting(Register::Timeout)), None);
    // One 50 ms drain before the command, then the 2 s command timeout.
    assert_eq!(elapsed_ms(before), 2050);
}

// ------------------------------------------------------------------------
// Garbage on the line
// ------------------------------------------------------------------------

#[test]
fn a_module_answering_garbage_is_not_detected_and_does_not_hang() {
    let module = VirtualGm65::at_baud(115200);
    module.set_reply_mode(ReplyMode::Garbage);
    let before = VirtualClock::now();
    let outcome = sim::run(init_scanner_multi_baud(module.host_uart()));
    assert_eq!(
        outcome.err().expect("garbage is not a detection").error,
        ScannerError::NotDetected
    );
    // The module answers garbage at once, so the init at 115200 costs only
    // its two 50 ms drains. The module does not speak 9600 or 57600, so
    // those two inits time out: 100 + 2 x 2100 ms.
    assert_eq!(elapsed_ms(before), 4300);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
}

#[test]
fn a_plain_init_against_garbage_costs_only_its_drains() {
    let module = VirtualGm65::at_baud(115200);
    module.set_reply_mode(ReplyMode::Garbage);
    let mut scanner = Gm65ScannerAsync::with_default_config(module.host_uart());
    let before = VirtualClock::now();
    assert_eq!(sim::run(scanner.init()), Err(ScannerError::NotDetected));
    // Two 50 ms drains; the garbage itself answers at once.
    assert_eq!(elapsed_ms(before), 100);
}

#[test]
fn garbage_after_bring_up_fails_the_command() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    module.set_reply_mode(ReplyMode::Garbage);
    assert!(!sim::run(scanner.set_setting(Register::Timeout, 0x14)));
    assert_eq!(sim::run(scanner.get_setting(Register::Timeout)), None);
    assert_eq!(
        sim::run(scanner.start_scanning(ScanPolicy::SilentContinuous)),
        Err(ScannerError::ConfigFailed)
    );
}

#[test]
fn a_corrupted_suffix_is_refused() {
    // `Gm65Response::parse` checks the response's last two bytes as well as
    // its prefix and its length: a response whose suffix the line corrupted
    // is not an answer, all through init.
    let module = VirtualGm65::at_baud(115200);
    module.set_reply_mode(ReplyMode::CorruptSuffix);
    let before = VirtualClock::now();
    let outcome = sim::run(init_scanner_multi_baud(module.host_uart()));
    let ladder_ms = elapsed_ms(before);
    let failure = outcome
        .err()
        .expect("a corrupted suffix is not a detection");
    assert_eq!(failure.error, ScannerError::NotDetected);
    let mut scanner = failure.scanner;
    // Not a scanner that was brought up: nothing it needs init for works.
    assert!(!scanner.status().initialized);
    // Nothing was written: init stopped at its first read.
    assert_eq!(module.register(Register::Timeout), 0x00);
    // The module is asked still, and nothing it answers is taken for a value.
    assert_eq!(sim::run(scanner.get_setting(Register::Timeout)), None);
    assert!(!sim::run(scanner.set_setting(Register::Timeout, 0x14)));
    assert_eq!(
        sim::run(scanner.start_scanning(ScanPolicy::SilentContinuous)),
        Err(ScannerError::NotInitialized)
    );
    // The module heard that read: it is the answer that was refused.
    let timeout_reads = module
        .host_frames()
        .iter()
        .filter(|frame| {
            frame.command == gm65_scanner::protocol::CMD_GET_PARAM
                && frame.address == Register::Timeout as u16
        })
        .count();
    assert_eq!(timeout_reads, 1);
    // The suffix alone: whole again, the same scanner finds the same module.
    module.set_reply_mode(ReplyMode::Honest);
    assert_eq!(sim::run(scanner.init()), Ok(ScannerModel::Gm65));
    assert_eq!(sim::run(scanner.get_setting(Register::Timeout)), Some(0x14));
    // Bounded, as against garbage: the module answers at once at 115200, so
    // that init costs only its two 50 ms drains, and the two rungs it does
    // not speak time out: 100 + 2 x 2100 ms.
    assert_eq!(ladder_ms, 4300);
    assert_eq!(module.host_bauds(), [9600, 57600, 115200]);
}

// ------------------------------------------------------------------------
// Codes
// ------------------------------------------------------------------------

#[test]
fn one_code_comes_out_whole_without_its_end_of_line() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    assert_eq!(module.unread_bytes(), 0);
    assert!(module.scan(b"https://example.com/r/abc"));
    assert_eq!(module.unread_bytes(), "https://example.com/r/abc".len() + 2);
    assert_eq!(
        sim::run(scanner.read_scan()),
        Some(b"https://example.com/r/abc".to_vec())
    );
    assert_eq!(scanner.state(), ScannerState::ScanComplete);
}

#[test]
fn two_codes_back_to_back_are_read_in_turn() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    assert!(module.scan(b"first"));
    assert!(module.scan(b"second"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"first".to_vec()));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"second".to_vec()));
}

#[test]
fn stale_response_bytes_before_a_code_are_stripped() {
    // The leak the crate documents (scanner_core.rs `strip_leaked_responses`):
    // a register response lands in front of a decode.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    module.leak_before_next_code(&success_response(0x01));
    module.leak_before_next_code(&success_response(0x01));
    assert!(module.scan(b"clean"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"clean".to_vec()));
}

#[test]
fn noise_bytes_between_codes_are_read_as_the_start_of_the_next_code() {
    // Finding #121: the GM65 scan stream is bare payload + EOL (`\r` or
    // `\r\n`, `docs/GM65-PROTOCOL-FINDINGS.md` "Scan Data Format", quoted in
    // `buffer.rs`), with no start-of-frame header, length, or checksum.
    // Because QR payloads may be arbitrary binary bytes (`PayloadType::Binary`),
    // non-EOL noise bytes before a code are indistinguishable on the wire from
    // the start of that code and stay attached to it; framing recovers at the
    // end of line so the code after it reads clean.
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    assert!(module.scan(b"first"));
    assert!(module.inject_noise(&[0x00, 0xFF]));
    assert!(module.scan(b"second"));
    assert!(module.scan(b"third"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"first".to_vec()));
    let mut expected = vec![0x00, 0xFF];
    expected.extend_from_slice(b"second");
    assert_eq!(sim::run(scanner.read_scan()), Some(expected));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"third".to_vec()));
}

#[test]
fn noise_between_codes_that_is_only_an_end_of_line_is_skipped() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    assert!(module.scan(b"first"));
    // An empty code: the module clearing its throat.
    assert!(module.inject_noise(b"\r\n"));
    assert!(module.scan(b"second"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"first".to_vec()));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"second".to_vec()));
}

#[test]
fn noise_between_commands_is_drained_before_the_next_one() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    // Half a frame and a stray byte, left on the line before a command.
    assert!(module.inject_noise(&[0x7E, 0x00, 0x55]));
    assert_eq!(sim::run(scanner.get_setting(Register::Timeout)), Some(0x14));
    assert_eq!(module.rejected_frames(), 0);
}

#[test]
fn a_code_longer_than_the_buffer_is_let_go_of_and_counted() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    assert!(module.scan(&too_long_code()));
    assert_eq!(sim::run(scanner.read_scan()), None);
    assert_eq!(scanner.overflows(), 1);
    // The read stopped where the code stopped fitting; the state says why.
    assert_eq!(
        scanner.state(),
        ScannerState::Error(ScannerError::BufferOverflow)
    );
    // The next read lets the rest of that code go, then reads the next one whole.
    assert!(module.scan(b"second"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"second".to_vec()));
    assert_eq!(scanner.overflows(), 1);
    assert_eq!(scanner.state(), ScannerState::ScanComplete);
}

#[test]
fn a_code_that_comes_in_two_pieces_is_read_once_whole() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    assert!(module.scan_raw(b"urn:bitcoin:"));
    // Nothing is complete yet: the read waits, and the timeout is virtual.
    let before = VirtualClock::now();
    assert!(sim::run(with_timeout(
        Duration::from_millis(200),
        scanner.read_scan()
    ))
    .is_err());
    assert_eq!(elapsed_ms(before), 200);
    assert!(module.scan_raw(b"1abc:def\r\n"));
    assert_eq!(
        sim::run(scanner.read_scan()),
        Some(b"urn:bitcoin:1abc:def".to_vec())
    );
}

#[test]
fn a_code_that_arrives_later_is_read_when_it_arrives() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    module.scan_after(Duration::from_millis(120), b"late");
    let before = VirtualClock::now();
    assert_eq!(sim::run(scanner.read_scan()), Some(b"late".to_vec()));
    assert_eq!(elapsed_ms(before), 120);
}

// ------------------------------------------------------------------------
// UART errors
// ------------------------------------------------------------------------

#[test]
fn a_uart_error_ends_the_read_and_the_next_code_still_reads() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    module.inject_read_error(ErrorKind::Other);
    assert_eq!(sim::run(scanner.read_scan()), None);
    assert_eq!(
        scanner.state(),
        ScannerState::Error(ScannerError::UartError)
    );
    assert!(module.scan(b"next"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"next".to_vec()));
    assert_eq!(scanner.state(), ScannerState::ScanComplete);
}

// ------------------------------------------------------------------------
// Baud
// ------------------------------------------------------------------------

#[test]
fn a_host_at_another_baud_hears_nothing_and_is_not_heard() {
    let module = VirtualGm65::at_baud(9600);
    let mut scanner = Gm65ScannerAsync::with_default_config(module.host_uart());
    // The host is at 115200, the module at 9600.
    assert_eq!(module.host_baud(), 115200);
    assert_eq!(sim::run(scanner.get_setting(Register::Timeout)), None);
    assert_eq!(module.unheard_bytes(), 9);
    assert_eq!(module.rejected_frames(), 0);
    assert!(module.host_frames().is_empty());
    // And a code the module decodes is lost on such a host.
    module.set_register(Register::Settings, 0x92);
    module.set_register(Register::ScanEnable, 0x01);
    assert!(module.scan(b"lost"));
    assert_eq!(module.lost_codes(), 1);
    assert_eq!(module.unread_bytes(), 0);
}

#[test]
fn find_baud_asks_the_module_its_rate() {
    let module = VirtualGm65::at_baud(9600);
    module.set_host_baud(9600);
    let mut scanner = Gm65ScannerAsync::with_default_config(module.host_uart());
    assert_eq!(
        sim::run(scanner.find_baud_rate()),
        Some(Gm65BaudRate::Bps9600)
    );
}

#[test]
fn a_factory_reset_returns_the_module_to_its_factory_state() {
    let module = VirtualGm65::at_baud(115200);
    let mut scanner = bring_up(&module);
    assert_eq!(module.register(Register::Settings), 0x92);
    assert!(sim::run(scanner.factory_reset()));
    assert_eq!(module.register(Register::Settings), 0xD1);
    assert_eq!(module.saved_register(Register::Settings), 0xD1);
    assert_eq!(module.baud(), 9600);

    // The host still listens at 115200: silence, for 2050 virtual ms.
    let before = VirtualClock::now();
    assert_eq!(sim::run(scanner.get_setting(Register::Timeout)), None);
    assert_eq!(elapsed_ms(before), 2050);

    // The ladder finds the module again at the factory rate.
    let (mut scanner, _) = find_from(scanner);
    assert_eq!(module.host_bauds(), [9600, 115200]);
    assert_eq!(module.baud(), 115200);
    sim::run(scanner.start_scanning(ScanPolicy::SilentContinuous)).unwrap();
    assert!(module.scan(b"back"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"back".to_vec()));
}

/// Run the baud ladder again on the scanner's wire.
fn find_from(scanner: Gm65ScannerAsync<HostUart>) -> (Gm65ScannerAsync<HostUart>, ScannerModel) {
    let (uart, ..) = scanner.into_parts();
    sim::run(init_scanner_multi_baud(uart))
        .unwrap_or_else(|_| panic!("the module answers at its factory rate"))
}

// ------------------------------------------------------------------------
// The decode engine
// ------------------------------------------------------------------------

#[test]
fn nothing_is_read_while_the_decode_engine_is_off() {
    // After a plain init the module is in command mode with scanning off.
    let module = VirtualGm65::at_baud(115200);
    let (mut scanner, _) = find(&module);
    assert!(!module.engine_on());
    assert!(!module.scan(b"missed"));
    assert_eq!(module.missed_scans(), 1);
    let before = VirtualClock::now();
    assert!(sim::run(with_timeout(Duration::from_secs(1), scanner.read_scan())).is_err());
    assert_eq!(elapsed_ms(before), 1000);
}

#[test]
fn a_command_mode_module_scans_on_trigger_only_if_its_firmware_does() {
    let module = VirtualGm65::at_baud(115200);
    module.set_command_trigger_scans(true);
    let (mut scanner, _) = find(&module);
    assert!(!module.engine_on());
    sim::run(scanner.trigger_scan()).unwrap();
    assert!(module.engine_on());
    assert!(module.scan(b"on command"));
    assert_eq!(sim::run(scanner.read_scan()), Some(b"on command".to_vec()));
    assert!(sim::run(scanner.stop_scan()));
    assert!(!module.engine_on());
    assert!(!module.scan(b"missed"));
    assert_eq!(module.missed_scans(), 1);
}
